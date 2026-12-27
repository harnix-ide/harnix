# Harnix V2 插件系统架构设计规格

本文件是 Harnix V2 插件系统的完整架构设计规格，对应需求条文 [FR-B1~FR-B13](../requirements/plugins.md) 与决策 D04、D05、D24、D34、D36、D39、D46、D60、D64、D65。前置背景和 SVN CLI 封装定案见 [plugins.md](plugins.md)。

**状态**：设计规格定稿待审（**尚未开始写代码**）。

---

## 1. 目标、边界与外部调研结论

### 1.1 设计目标
用**一套清单、一套权限模型、一个服务端宿主总线**，把 Harnix 的全部扩展能力统一起来：
1. **Agent 扩展包（L0）**：统一打包、安装、启停已有的 Skills、斜杠命令、自定义子代理、Hooks、MCP Server、角色模板、配色主题与语言高亮查询。
2. **内置静态模块（L1）**：平滑承接现有的 `crates/harnix-workspace/src/modules.rs`（`ModuleHost`），同进程零开销。
3. **沙箱计算插件（L2 WASM）**：基于 `wasmtime` + WASI 0.2 Component Model（WIT），提供微秒级边界调用、内存上限与 Epoch 超时中断。
4. **进程外插件（L3）**：任意语言编写的独立子进程，跑在现有 D65 OS 沙箱里，支持二进制优先协议与 JSON-RPC 2.0 兼容模式。
5. **跨端声明式 UI**：插件在 `harnixd` 侧输出结构化控件树，`rune` 桌面端和未来 Web/PWA 瘦客户端各自原生渲染，零 WebView 依赖。

### 1.2 硬边界（必须遵守）
- **瘦客户端定位**：所有第三方插件只在 `harnixd` 运行，桌面端和移动 Web 端绝不执行第三方插件代码；SSH 远程开发时插件随远端 `harnixd` 运行，本地客户端零安装。
- **内存安全红线**：业务、核心、协议和插件数据结构 crate 维持 `unsafe_code = "forbid"`。
- **热路径保护**：60fps 键盘输入、光标移动、文本缓冲编辑、滚动渲染禁止跨 L2/L3 边界；插件交互全部走批量异步接口或去抖事件。
- **默认零权限 + Fail-Closed**：插件默认无文件系统写、无外网、无子进程、无宿主机凭据访问；沙箱不可用时拒绝裸跑。
- **本期不做**：其他生态格式（Claude Code / OpenCode / DeepSeek Harness）的兼容转换导入器、中心化官方商店服务端、WebView 嵌入式前端扩展均放到后续阶段，本期核心宿主只认 Harnix 原生格式。

### 1.3 主流方案调研取舍

| 参考对象 | 吸收的优点 | 规避的短板 |
| --- | --- | --- |
| **Zed Extensions** | Wasmtime + Component Model + WIT 类型安全边界；用 WASM 胶水动态托管外部 LSP/工具；细粒度 Capability 门控 | 扩展面偏编辑器语言配置，缺少 Agent 工具/Hook/声明式业务面板协议 |
| **DeepSeek Harness (`dsh`)** | Git 仓库直接导入（`github:owner/repo#ref`）、本地目录热加载不重启、不弹“未签名”红字恐吓；基于 Cordis 的可逆副作用（Disposer）彻底回收；Fail-Closed 沙箱与无头模式 `ask -> deny` | 插件直接跑在宿主进程内权限面偏宽；跟踪分支动态拉取易产生上游静默变更风险 → Harnix 改用独立沙箱 + `plugins.lock.json` 锁定 `commit_sha` |
| **Claude Code / OpenCode** | 用单一清单打包 Skills / Commands / Agents / Hooks / MCP；结构化事件总线与 `PreToolUse` / `PostToolUse` 拦截 | 缺乏强隔离的 WASM 计算层和跨端原生声明式 UI 协议 |

---

## 2. 总体架构与 Crate 边界

### 2.1 系统分层与数据流

```mermaid
flowchart TB
    subgraph Client["瘦客户端（不跑第三方插件代码）"]
        Desk["harnix-desktop (rune 原生渲染)"]
        Web["未来 Web/PWA 瘦客户端"]
    end

    Proto["harnix-protocol (yamux + protobuf v2)\n命令 / 声明式 UI 树 / 动作事件 / 插件管理 RPC"]

    subgraph Server["harnixd（服务端单宿主总线）"]
        Host["PluginHost\n安装 / 锁定 / 懒激活 / PluginScope 回收"]
        Gate["CapabilityGate + Audit\n能力鉴权 / D60 出境 / 加密审计链"]
        L0["L0 声明加载器\nSkills / Commands / Agents / Hooks / MCP / Roles / Themes"]
        L1["L1 内置模块\n静态 trait（升级 ModuleHost）"]
        L2["L2 WASM 宿主\nharnix-plugin-wasm (wasmtime + WIT)"]
        L3["L3 进程外宿主\nD65 OS 沙箱 + Protobuf / JSON-RPC"]
        Agent["harnix-agent\nToolSearch / Hook 管线 / 角色路由 / 影子快照"]
    end

    Desk <--> Proto
    Web <--> Proto
    Proto <--> Host
    Host --> Gate
    Host --> L0
    Host --> L1
    Host --> L2
    Host --> L3
    L0 --> Agent
    L2 --> Gate
    L3 --> Gate
    L2 <--> Agent
    L3 <--> Agent
```

### 2.2 Workspace Crate 规划
按 D64 纪律，V2 内部 crate 默认继续保持 `publish = false`，只有对外 SDK 门面在正式发布对外生态时按需单独发布：

| Crate | 定位与职责 | 依赖约束 |
| --- | --- | --- |
| `crates/harnix-plugin` | 清单解析与校验、Capability 类型与策略求值、`plugins.lock.json` 读写、声明式 UI Schema、L3 协议编解码、无头 `MockPluginHost` | 纯数据结构与协议，**禁止引入 `wasmtime`、渲染库和网络库**，`unsafe_code = "forbid"` |
| `crates/harnix-plugin-wasm` | `wasmtime` Engine/Store 封装、WIT 宿主绑定、Epoch 定时中断、内存/句柄限流 | 作为 `harnixd` 可选 feature（`wasm-plugins`，默认开启；极简离线构建可关闭） |
| `crates/harnix-protocol`（扩展） | 新增插件管理 RPC、声明式 UI 快照/增量更新、UI 动作回调与状态栏消息 | 沿用现有 `yamux` + protobuf v2 帧协议 |
| `crates/harnixd`（扩展） | `PluginHost` 生命周期调度、`PluginScope` 副作用回收、L3 沙箱子进程监督与熔断 | 复用 `harnix-agent` 的 D65 沙箱、D60 出境与加密审计链 |
| `crates/harnix-desktop`（扩展） | 「设置 → 插件」管理界面、5 槽位与 14 类声明式原语原生渲染、故障降级卡片 | 仅渲染与采集交互，不加载任何插件代码 |
| `harnix-plugin-sdk`（后续对外） | 面向 Rust 插件作者的门面 crate（封装 WIT 绑定与 UI Builder），配套 `wit/` 与 `proto/harnix_plugin_v1.proto` | 仅对外 SDK 首发时按 D64 例外发布 |

### 2.3 四级承载层分工
单个插件可以在同一份 `harnix-plugin.json` 中自由组合任意层：

| 层 | 载体形态 | 典型用途 | 冷启动与边界开销 |
| --- | --- | --- | --- |
| **L0 声明层** | Markdown / JSON / TOML / `.scm` | Skills、斜杠命令、子代理、Hooks、MCP 声明、角色模板、配色主题、Tree-sitter 高亮查询 | 零代码执行，毫秒级加载 |
| **L1 内置层** | 第一方 Rust 静态 trait | 内核级高频功能（字数统计、内置 Git、内置命令） | 零（同进程） |
| **L2 WASM 层** | `.wasm` Component（WASI 0.2） | 自定义 Agent 工具、毫秒级 Hook、格式化/Lint、命令处理、声明式 UI 面板后端 | 冷启动 <100ms，微秒级批量边界调用 |
| **L3 进程外层** | 任意语言可执行文件/脚本 | SVN CLI 封装、重型外部工具、Python/Node/Go 生态扩展、定制分析服务 | 冷启动 <500ms，进程+OS 沙箱边界 |

### 2.4 统一插件清单（`harnix-plugin.json`）
位于插件根目录 `harnix-plugin.json`（兼容 `.harnix-plugin/plugin.json`）。缺失必填字段或声明非法作用域时拒绝加载并给出精确字段报错（FR-B2）。

```json
{
  "schema_version": 1,
  "id": "acme.svn-tools",
  "name": "SVN 工作流与面板",
  "version": "1.2.0",
  "api_version": ">=1.0, <2.0",
  "description": "提供 SVN 状态面板、XML 后端命令与 Agent SVN 技能",
  "license": "Apache-2.0",
  "publisher": "acme-dev",
  "activation_events": [
    "onWorkspaceContains:.svn",
    "onCommand:svn.status",
    "onView:svn.panel",
    "onTool:svn_status"
  ],
  "capabilities": [
    { "resource": "fs.read", "scope": ["workspace/**"] },
    { "resource": "proc.exec", "scope": ["svn"], "args_allow": ["status", "diff", "info", "log", "update", "commit"] },
    { "resource": "ui.panel", "scope": ["drawer_tab:svn.panel", "statusbar_item:svn.branch"] }
  ],
  "contributions": {
    "skills": ["skills/"],
    "commands": ["commands/"],
    "agents": ["agents/"],
    "hooks": "hooks/hooks.json",
    "mcp_servers": "mcp.json",
    "roles": "roles.json",
    "themes": ["themes/"],
    "config_schema": "config.schema.json",
    "palette_commands": [
      { "id": "svn.status", "title": "SVN: 刷新状态", "default_key": "CmdOrCtrl+Shift+S" }
    ],
    "tools": [
      { "name": "svn_status", "summary": "查询当前工作副本的 SVN XML 变更状态", "read_only": true }
    ],
    "views": [
      { "id": "svn.panel", "slot": "drawer_tab", "title": "SVN" },
      { "id": "svn.branch", "slot": "statusbar_item", "title": "SVN 状态" }
    ]
  },
  "runtime": {
    "wasm": {
      "entry": "bin/plugin.wasm",
      "memory_limit_mb": 64,
      "timeout_ms": 5000
    },
    "process": {
      "entry": "bin/harnix-svn-plugin",
      "args": [],
      "protocol": "protobuf-v1",
      "transport": "stdio",
      "sandbox_profile": "default"
    }
  },
  "dependencies": [
    { "id": "harnix.vcs-common", "version": "^1.0" }
  ]
}
```

清单治理规则：
- **命名空间隔离**：所有对外注册的命令、工具、斜杠命令、Skill、子代理、视图 ID 统一以 `<plugin_id>:` 作为规范全名（无冲突时命令面板与 `@` 引用支持短名，冲突时要求带命名空间）；**禁止注册或覆盖内置核心工具名**（如 `fs_read`、`fs_write`、`fs_edit`、`apply_patch`、`proc_exec` 等）。
- **懒激活**：工作区启动时仅读清单并建立 L0 索引与命令/视图占位，命中 `activation_events` 后才拉起 L2/L3。
- **可移植路径变量**：仅支持 `${HARNIX_PLUGIN_ROOT}` 和 `${WORKSPACE_ROOT}`，展开后经过 `canonicalize` + 符号链接穿越校验，越界即拒。
- **依赖拓扑与版本矩阵**：加载前做 DAG 拓扑排序，检测循环依赖与 `api_version` 不兼容（FR-B5/B6）；1.0 前不兼容改动附迁移说明，1.0 后至少兼容前两个次版本。

---

## 3. 权限能力模型、运行期沙箱与信任策略

### 3.1 导入信任策略：来源透明 + 首次锁定（TOFU），不做“未签名”红字阻力
借鉴 `deepseek-harness` 的开发者友好体验，同时补齐供应链防篡改：
- **零阻力直装**：支持 Git 仓库（`github:owner/repo#tag` 或任意 Git URL）、本地开发目录（`link:/path`）、离线压缩包与静态 Registry JSON；**普通开源 Git/本地插件不要求签名，也不弹“未签名”红字恐吓**。
- **来源中性展示 + Commit/内容哈希锁定**：
  - 安装时立即将分支或标签解析为具体 `commit_sha`，并计算整个插件目录树的 `content_sha256` 写入用户目录的 `plugins.lock.json`；
  - 界面客观显示来源标签（如 `GitHub · owner/repo @ a1b2c3d`、`本地链接`、`离线包`）；
  - **禁止静默后台自动更新**：绝不背着用户拉取远端新提交；仅当用户主动点击「更新」时才拉新版本；非 `link:` 模式下若磁盘文件与 lockfile 哈希不符，拒绝加载并提示核验。
- **签名验签为可选增强（FR-B8）**：
  - 若官方源或企业内网源附带 Ed25519 签名并命中信任公钥，展示低调的「已验证」徽章；
  - 只有当管理员显式配置 `plugins.require_signature = true` 时，才拦截无签名插件。个人和开源用户默认关闭。
- **防仓库自我授信**：项目里的 `.harnix/plugins.json` 只能写“推荐插件清单”，打开新仓库时只做提示，绝不自动下载、启用或授权。
- **升级权限差分**：用户主动升级插件时，若新版本 `capabilities` 与旧版完全一致则沿用原授权；一旦新增能力或扩大作用域，自动暂停并要求用户确认新增项。

### 3.2 能力分级与 `CapabilityGate`
能力以 `(resource, action, scope)` 三元组表达，按风险分三档控制交互频次（既安全又不弹窗轰炸）：

| 风险档 | 能力 | 作用域示例 | 授权与交互策略 |
| --- | --- | --- | --- |
| **低风险（声明/展示）** | `ui.panel` / `ui.statusbar` / `config.read` / `events.subscribe` / L0 纯文本（Skills/Commands/Themes） | 指定槽位 ID、插件自身配置键、只读事件白名单 | 安装并启用时随插件卡片一并生效，不单独弹窗 |
| **中风险（只读与扩展注册）** | `fs.read` / `vcs.read` / `lsp.query` / `agent.tool.register` / `agent.context` | 工作区 glob（**硬排除** `~/.ssh`、`.harnix/credentials*`、`.harnix/secrets/`） | 安装确认卡片合并展示，可随时在设置页撤销 |
| **高风险（写入/外联/执行/拦截）** | `fs.write` / `fs.delete` / `proc.exec` / `net.fetch` / `vcs.write` / `hook.intercept` / `agent.spawn` | 目录 glob、命令 + 参数白名单、域名白名单 | **默认关闭**；需人工显式勾选或首次触发走审批门；无头模式下 `ask` 自动解析为 `deny` |

硬红线（不可通过任何清单或配置绕过）：
- 任何插件禁止读取宿主凭据库、加密审计密钥、SSH 私钥、宿主进程环境变量里的第三方 API Key。
- L0 提示词/Skill/子代理正文一律过 `sanitize_instruction_text` 清洗，且明确不可绕过沙箱和审批。
- 授权记录（`CapabilityGrant`）持久化在用户级配置目录并绑定 `plugin_id + content_sha256 + workspace_id`，绝不写进项目仓库。
- **撤销即刻生效**：移除 Grant 后，下一次宿主调用立即拦截；若撤销的是 L3 启动时下发给 OS 沙箱的权限（如 `net.fetch`、`fs.write`），宿主立刻按收紧后的沙箱策略重启该 L3 进程。
- **加密审计全覆盖**：插件安装、来源/哈希变更、授权/撤销、高风险调用与越权拒绝全部写入 `crates/harnix-agent/src/audit.rs` 加密审计链，支持按 `plugin_id` 检索导出。

### 3.3 分层隔离与 Fail-Closed 沙箱
- **L0**：单文件体积与总文件数硬上限，拒绝任何指向插件目录外的符号链接；内嵌 `hooks` / `mcp_servers` 走工作区信任门控与现有沙箱/熔断器。
- **L2 WASM（`wasmtime`）**：
  - 不挂载宿主默认 WASI FS/Socket，全部 I/O 只能通过 Harnix 注入的 WIT 宿主函数过 `CapabilityGate`；
  - 每个插件独立 `Store`，硬配三道熔断：**内存上限**（默认 64 MiB，上限 256 MiB）、**Epoch 中断**（后台线程 10ms tick，单次调用默认 5s 超时强杀死循环）、**ResourceTable 句柄数上限**（默认 1,024，防句柄泄漏 DoS）；
  - 60 秒内连续 Trap/超时 3 次自动进入 `Faulted` 熔断状态。
- **L3 进程外**：
  - 强制经现有 D65 OS 沙箱拉起（Linux `bwrap`/Landlock、macOS `.sbpl`、Windows AppContainer/WSL2）+ `build_scrubbed_env` 清洗环境变量；
  - **Fail-Closed**：沙箱初始化失败时拒绝裸跑（除非用户已显式切至无沙箱档位）；
  - 默认无网络、工作区只读、仅插件私有数据目录 `~/.harnix/plugin-data/<plugin_id>/` 可写；
  - 获授 `net.fetch` 后仍强制遵守工作区 **D60 出境模式**（`LocalOnly` 一律拦截外网）+ DNS/IP SSRF 黑名单。

---

## 4. 宿主运行时、协议与 Agent 深度融合

### 4.1 生命周期状态机与 `PluginScope` 可逆回收
```text
Installed ──► Loaded(L0 索引生效) ──► Active(L2/L3 懒激活) ──► Unloaded
                                          │          ▲
                                          ▼          │ (手动重载 / 退避重启)
                                   Faulted / Suspended
```

借鉴 `dsh`（Cordis）的可逆作用域设计，每个启用中的插件在 `PluginHost` 里拥有唯一 `PluginScope`：
- 该插件注册的命令、键位、Agent 工具、Skill、Hook、事件监听、声明式 UI 槽位、L2 Store、L3 子进程句柄全部登记在 `PluginScope` 下；
- 停用、卸载或 `link:` 热重载时，宿主按 `PluginScope` 逆序一键销毁全部注册项并向客户端广播移除通知，做到**热切换零重启、零残留**。

### 4.2 L0 桥接与 L1 升级
- **L0 桥接**：插件内声明的资源由 `PluginHost` 统一注入现有子系统（`SkillCatalog`、`CustomSlashCommand`、`CustomSubagentSpec`、`Hooks`、`McpManager`、D24 角色表、`harnix-theme`）。优先级固定为：**工作区本地 `.harnix/` > 已启用插件 > 内置默认**。
- **L1 升级**：现有 `crates/harnix-workspace/src/modules.rs` 的 `L1Module` 保持静态分发零开销，向 `PluginHost` 暴露元信息、命令与状态栏，与外部插件在同一管理视图里可见。

### 4.3 L2 WASM 宿主与 WIT 契约骨架（`harnix:plugin@1.0.0`）
WASM 执行统一放到专用 `spawn_blocking` 线程池，禁止阻塞 `tokio` 异步运行时。接口全部面向批量数据：

```wit
package harnix:plugin@1.0.0;

interface types {
    record kv { key: string, value: string }
    record file-slice { path: string, start-line: u32, end-line: u32, content: string }
    record tool-call { name: string, arguments-json: string, call-id: string }
    record tool-output {
        content: string,
        is-error: bool,
        ui-card-json: option<string>, // 可选声明式结果卡片
    }
    record hook-event { kind: string, payload-json: string }
    record hook-decision {
        decision: string,             // "allow" | "deny" | "ask"
        reason: option<string>,
        updated-input-json: option<string>,
        additional-context: option<string>,
    }
    record host-event { kind: string, timestamp-ms: u64, payload-json: string }
    record ui-action { view-id: string, action-id: string, form-values: list<kv>, selected-ids: list<string> }
}

interface host-workspace {
    use types.{file-slice};
    workspace-root-name: func() -> string;
    read-files-batch: func(paths: list<string>, max-bytes-each: u32) -> result<list<file-slice>, string>;
    propose-edit: func(path: string, new-content: string, summary: string) -> result<string, string>;
    query-git-status: func() -> result<string, string>;
    query-diagnostics-batch: func(paths: list<string>) -> result<string, string>;
}

interface host-exec {
    run-allowed-command: func(program: string, args: list<string>, cwd: option<string>) -> result<string, string>;
    http-fetch: func(method: string, url: string, headers: list<tuple<string, string>>, body: option<list<u8>>) -> result<tuple<u16, list<u8>>, string>;
}

interface host-ui {
    render-view: func(view-id: string, tree-json: string) -> result<_, string>;
    open-modal: func(modal-id: string, tree-json: string) -> result<_, string>;
    update-statusbar: func(item-id: string, text: string, tooltip: option<string>, tone: string) -> result<_, string>;
    notify: func(level: string, message: string);
}

interface host-storage {
    get-config-json: func() -> string;
    kv-get: func(key: string) -> option<string>;
    kv-set: func(key: string, value: string) -> result<_, string>;
}

world harnix-plugin-v1 {
    import host-workspace;
    import host-exec;
    import host-ui;
    import host-storage;

    export activate: func() -> result<_, string>;
    export deactivate: func();
    export run-command: func(cmd-id: string, args-json: string) -> result<string, string>;
    export invoke-tool: func(req: types.tool-call) -> result<types.tool-output, string>;
    export resolve-context: func(query: string) -> result<string, string>;
    export on-hook: func(ev: types.hook-event) -> result<types.hook-decision, string>;
    export on-events-batch: func(events: list<types.host-event>);
    export on-ui-action: func(act: types.ui-action) -> result<_, string>;
}
```

关键点：
- 写文件统一走 `propose-edit`，自动接入 `harnix-agent` 的影子快照、待审补丁和一键回滚，插件无法绕过回滚安全网。
- 未使用的 export 函数按组件可选绑定处理（例如纯工具插件只需导出 `invoke-tool`）。

### 4.4 L3 进程外宿主协议与监督（FR-B4 / FR-B7）
- **传输**：默认 `stdio`（与 D65 沙箱天然贴合）；支持本地 `Unix Domain Socket / Windows Named Pipe` 供常驻服务复用。
- **双协议**：
  - **主协议（`protobuf-v1`）**：复用 `harnix-protocol` 的 length-prefixed Protobuf over `yamux`，消息体与上述 WIT 接口 1:1 同构，支持大块二进制 Diff/文件流、并发多路复用与取消令牌。
  - **兼容协议（`jsonrpc-2.0`）**：标准 JSON-RPC 2.0（`Content-Length` 帧或 NDJSON），方便 Python / Node / Go 开发者零额外依赖接入；文档明确标注**不适用于高频路径**。
- **监督与熔断**：15s 心跳探活；非预期退出按 `1s → 3s → 10s` 指数退避重启；60s 内连续崩溃 3 次熔断为 `Faulted`，保存最近 4 KiB stderr 供用户在设置页排查。
- **与 LSP / DAP / MCP 的职责边界**：标准 LSP、DAP、MCP 仍由 `harnixd` 原生管理器直接托管；插件可在清单声明静态配置，或通过 L2/L3 回调动态返回某个语言服务器/MCP 的启动命令与安装引导。

### 4.5 与 Agent 内核的深度融合
1. **延迟工具发现（`ToolSearch`）**：插件在清单或激活期注册的工具默认进延迟注册表，系统提示词只挂极简目录，Agent 按需搜到才加载完整 JSON Schema，避免多插件撑爆上下文。
2. **毫秒级 WASM 钩子**：`PreToolUse` / `PostToolUse` / `UserPromptSubmit` / `PreCompact` / `Stop` 支持 L2 WASM 实现，免去每次触发拉起 shell 子进程的开销。
3. **自定义角色与 `@` 上下文源**：插件可注册 D24 扩展角色，也可提供 `@<plugin_id>:<query>` 动态上下文检索（如 `@svn:diff`）。
4. **去抖事件总线**：文件保存、诊断变化、Git HEAD 变更、会话开始/空闲等事件在 `harnixd` 侧经 `150ms` 去抖并批量合并后异步投递，绝不阻塞编辑器或 Agent 主循环。

---

## 5. 声明式 UI 协议与跨端原生渲染

插件不画像素、不带 WebView，只通过 `host-ui` 输出结构化控件树，由 `harnix-desktop`（`rune`）和未来 Web 端按 `harnix-theme` 统一原生渲染。

### 5.1 开放的 5 个槽位

| 槽位 | 所在位置 | 约束与用途 |
| --- | --- | --- |
| `drawer_tab` | 右侧工作抽屉新增标签页 | 主力业务面板（SVN、测试树、数据库、任务面板） |
| `sidebar_section` | 左侧栏可折叠区块 | 紧凑列表（书签、环境、快捷入口） |
| `statusbar_item` | 底部状态栏胶囊项 | 短文本 + 语义色 + tooltip + 点击命令 |
| `agent_tool_card` | Agent 流式对话工具结果区 | 插件工具返回的结构化富卡片（表格、状态、Diff、操作按钮） |
| `modal_form` / `toast` | 临时表单弹窗与通知条 | 命令触发的输入确认（如提交说明、分支选择）与结果反馈 |

### 5.2 14 类声明式组件原语与语义令牌
颜色和字体仅允许使用 `harnix-theme` 语义令牌（`primary` / `muted` / `accent` / `success` / `warning` / `danger` / `mono`），禁止硬编码 RGB/Hex 破坏深浅色主题：

- **布局（4 类）**：`Stack`（`row` / `column`、间距、对齐）、`Scroll`、`Card`、`Section`（可折叠标题区）
- **展示（6 类）**：`Text`、`Badge`、`Markdown`（复用 GFM 渲染）、`CodeDiff`（复用并排/行内 Diff 视图）、`Tree`（图标、右置元信息、懒展开）、`Table`（列对齐、排序、选中、宿主虚拟滚动 + `load_more` 分页）
- **交互（4 类）**：`Button`（`primary` / `secondary` / `ghost` / `danger`）、`Input`（单行/多行/搜索框）、`Toggle`、`Select`

**内置宿主快捷动作**（按钮直接声明，客户端/宿主直达，免插件多绕一轮）：
- `open_file { path, line }`
- `copy_text { text }`
- `send_to_agent { prompt }`（一键把面板里的报错或条目发给 Agent 排查）
- `run_command { command_id, args }`

### 5.3 单向数据流与热路径保护
- **表单输入全在客户端本地**：`Input` 打字、列表滚动、树节点悬停完全在 `rune` / Web 本地 60fps 完成，**绝不按每次按键发 RPC**；仅在点击按钮、切换开关/下拉、回车提交或搜索框 `300ms` 去抖后，将 `UiAction { view_id, action_id, form_values, selected_ids }` 打包发往 `harnixd`。
- **增量与节流**：插件推送 `UiViewSnapshot`（或按稳定 `key` 局部更新 `UiViewPatch`）；`harnixd` 对同一视图按 `33ms` 合并最新帧，单视图硬限 `1,000` 个可见节点、单帧载荷上限 `256 KiB`，校验通过后广播给订阅该工作区的全部客户端。
- **故障降级**：插件超时、崩溃或熔断时，客户端自动将该插件槽位降级为统一错误卡片（含错误摘要 +「查看日志 / 重载插件」按钮），绝不影响主界面。

---

## 6. 多源分发、配置治理、无头测试与落地路线

### 6.1 四种原生分发源与 `plugins.lock.json`
1. **Git 仓库直装**：`github:owner/repo#tag` 或任意 Git URL；安装时克隆并锁定 `commit_sha` + 目录树 `content_sha256`。
2. **本地链接开发（`link:/abs/path`）**：直接挂载本机插件目录，修改清单、L0 文件或重编 `.wasm` 后支持一键热重载，无需重启。
3. **离线压缩包（`.hpx` / `.tar.gz`）**：满足离线与内网分发。
4. **去中心化 Registry JSON**：纯静态 JSON 索引（列 `id`、`version`、`description`、`source`、`sha256`、可选 `ed25519_sig`），支持官方源和团队自建源并存。

`~/.harnix/plugins.lock.json` 结构示例：

```json
{
  "schema_version": 1,
  "plugins": {
    "acme.svn-tools": {
      "version": "1.2.0",
      "source": { "kind": "git", "url": "https://github.com/acme/harnix-svn.git", "ref": "v1.2.0", "commit": "a1b2c3d4..." },
      "content_sha256": "e3b0c442...",
      "signature_status": "none",
      "enabled": true,
      "installed_ms": 1798270000000
    }
  }
}
```

### 6.2 三级配置与 CLI / 桌面端管理
- **三级配置（D36）**：插件清单声明 `config_schema`，自动接入「用户 → 项目 → 工作区」三级合并与 JSON Schema 校验，非法配置精确报到路径和字段；插件凭据走宿主凭据库按 `plugin_id` 隔离，不入明文配置。
- **CLI 命令**：
  - `harnix plugin list` / `inspect <id>`
  - `harnix plugin add <git-url | link:path | file.hpx | id@registry>` / `remove <id>`
  - `harnix plugin enable <id>` / `disable <id>` / `reload <id>` / `update [id]`
  - `harnix plugin grant <id> <cap>` / `revoke <id> <cap>`
  - `harnix plugin check <dir>`（开发者静态体检）
- **桌面端「设置 → 插件」**：
  - 统一展示内置 L1 模块与外部插件（来源徽章、状态 `Loaded / Active / Faulted`、内存/重启次数）；
  - 顶部输入框直接粘贴 Git 仓库、本地目录或离线包一键安装；
  - 详情抽屉内提供权限逐项开关、Schema 生成的配置表单、最近日志、重载与检查更新按钮。

### 6.3 无头测试与一致性套件（FR-B7 / FR-B9）
- `crates/harnix-plugin` 提供无头 `MockPluginHost`：插件作者可在无 GUI 的 CI 环境里完成清单校验、权限越权拦截、L2 WIT / L3 协议调用、Agent 工具输出验证、声明式 UI 树快照与 `UiAction` 回放测试。
- `harnix plugin check <dir>` 一键验证：清单 Schema、路径防穿越、命名空间冲突、协议一致性测试套件、冷启动基准（L2 <100ms、L3 <500ms）与 UI 载荷上限。

### 6.4 分阶段实施路线（每阶段可独立验收）

| 阶段 | 核心交付 | 出口验收标准 |
| --- | --- | --- |
| **P1：宿主底座 + L0 声明包 + 分发管理** | `crates/harnix-plugin`、`harnixd` `PluginHost` / `PluginScope` / `CapabilityGate`、`plugins.lock.json`、Git/本地链接/离线包安装与热重载、CLI 与设置页管理；收编现有 Skills/Commands/Agents/Hooks/MCP/主题与 L1 `ModuleHost` | Git 与本地目录导入 L0 插件秒级生效、停用零残留；权限撤销即时生效并写入加密审计链 |
| **P2：声明式 UI 协议 + 桌面端渲染** | `harnix-protocol` 扩充 UI 与动作 protobuf 消息；`harnix-desktop`（`rune`）落地 5 槽位 + 14 类原生组件、33ms 节流与故障降级卡片 | 插件面板在 `rune` 深浅主题一致，输入/滚动 60fps 零 RPC 阻塞，插件异常自动降级 |
| **P3：L2 WASM 宿主 + Rust SDK** | `crates/harnix-plugin-wasm`（`wasmtime` + WASI 0.2 WIT、Epoch 中断、内存/句柄上限）、WASM 毫秒级 Hook 与自定义 Agent 工具（接 `ToolSearch`）、`harnix-plugin-sdk` 内部版 | 死循环/超内存 WASM 准确熔断不拖垮 `harnixd`；冷启动 <100ms；无头 `MockPluginHost` 全绿 |
| **P4：L3 进程外宿主 + SVN 标杆插件** | D65 沙箱 L3 子进程监督、Protobuf over `yamux` + JSON-RPC 2.0 双协议一致性测试套件；落地首个完整标杆插件 **SVN**（L0 技能 + L3 `svn --xml` + 声明式右侧抽屉/状态栏） | L3 崩溃退避重启与 3 次熔断通过；SVN 插件端到端跑通 status/diff/log/commit 且零侵入内核 |
| **后续扩展（本期外）** | 其他生态格式兼容导入器、官方 Registry 索引、按 D64 发布对外 SDK crate、Web 瘦客户端声明式 UI 渲染器 | 按实际生态需求另行排期 |
