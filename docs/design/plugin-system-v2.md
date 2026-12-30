# Harnix V2 插件系统架构设计规格

2026-12-27 评审修订。本文规定 V2 的实现与验收条件。截至 2026-12-30（`v0.3.3`），[P0](../reports/plugin-p0.md)–[P4](../reports/plugin-p4.md) 以及跨平台隔离、Agent/WASM/UI 接入、WASM 启动事件自动激活、第一方 SVN 插件桌面端全流程与复查修复（见[插件验收报告](../reports/plugin-review.md)）均已实现并通过自动化验收。宿主默认仍保持 `declarative_only`，可通过 `--plugin-runtimes` 显式启用。Windows 真机运行时、真实系统 `svn`/`svnadmin` CLI 与远端 SVN 仓库、桌面 GPU 窗口手工点击和 SSH 远端工作区尚待真机验证。V1 仍只提供第一方 L1 模块。[桌面版发布计划](../requirements/desktop-release.md)不变。下文 P0–P4 仅指插件系统内部的开发顺序。

依据为[插件需求 FR-B1–B13](../requirements/plugins.md)、[决策 D04、D05、D24、D34、D36、D37、D39、D46、D60、D64、D65、D67、D69](../decisions.md)。SVN 命令处理见[插件运行时](plugins.md)。

## 1. 目标与边界

### 1.1 插件作者能做什么

- 用一份清单发布 Skills、斜杠命令、角色、子代理模板、配色和高亮查询。需要运行 Hook 或 MCP Server 时另行声明。
- 用 WASM 组件实现格式化、分析或 Agent 工具。依赖本机工具链时也能使用独立进程。
- 从服务端提供面板、状态栏和工具结果卡片。桌面端与未来的 Web 端按同一份数据渲染。

### 1.2 宿主必须保证什么

- 第三方代码只在 `harnixd` 一侧运行。SSH 项目使用远端宿主。本地编辑器命令保留在客户端。轻量模式不加载插件宿主。
- 键盘输入、光标移动、文本编辑和滚动不等待插件 RPC。插件只接收批量或去抖后的事件。
- 声明和安装不授予执行权限。插件隔离条件不满足时拒绝启动。业务、核心和协议 crate 保留 `unsafe_code = "forbid"`。
- 本期只读 Harnix 原生格式。第三方格式导入、中心化商店和 WebView 扩展不在本期范围。

### 1.3 参考方案

| 参考对象 | Harnix 采用的做法 |
| --- | --- |
| Zed Extensions | 用 Wasmtime 和 WIT 约束组件接口。外部服务仍由宿主管理 |
| DeepSeek Harness | 支持 Git 导入、本地开发和按实例回收资源。远端版本锁定到提交，更新由用户发起 |
| Claude Code / OpenCode | 用一份清单管理 Skills、命令、Agent、Hook 和 MCP。执行时保留每项贡献的来源和权限 |
| [Winc 调研](../reports/winc-plugin-research.md) | 按来源和子目录查更新，确认时复查发布者和目标版本，区分下架与封禁。Harnix 按工作区切换版本 |

## 2. 总体架构与 Crate 边界

### 2.1 系统分层与数据流

```mermaid
flowchart TB
    subgraph Client["瘦客户端（仅含内置代码）"]
        Desk["harnix-desktop (rune 原生渲染)"]
        L1["内置 L1 / ModuleHost"]
        Web["未来 Web/PWA 瘦客户端"]
    end

    Proto["harnix-protocol (yamux + protobuf v2)\n命令 / 声明式 UI 树 / 动作事件 / 插件管理 RPC"]

    subgraph Server["harnixd（服务端单宿主总线）"]
        Host["PluginHost\n安装 / 锁定 / 懒激活 / PluginScope 回收"]
        Gate["CapabilityGate + Audit\n能力鉴权 / D60 出境 / 加密审计链"]
        L0["L0 声明加载器\nSkills / Commands / Agents / Hooks / MCP / Roles / Themes"]
        L2["L2 WASM 宿主\nharnix-plugin-wasm (wasmtime + WIT)"]
        L3["L3 进程外宿主\nD65 OS 沙箱 + Protobuf / JSON-RPC"]
        Agent["harnix-agent\nToolSearch / Hook 管线 / 角色路由 / 影子快照"]
    end

    Desk <--> Proto
    Web <--> Proto
    Desk --> L1
    Proto <--> Host
    Host --> L0
    Host --> L2
    Host --> L3
    L0 --> Gate
    L2 --> Gate
    L3 --> Gate
    Host --> Gate
    Gate <--> Agent
```

客户端本地命令由桌面端的 `ModuleHost` 执行。服务端把命令目录同步给客户端，插件管理、授权和工作区操作的最终决定权在服务端。

### 2.2 Workspace Crate 规划
按 D64，内部 crate 保持 `publish = false`。只有 SDK 门面可在对外发布时单独开放。

| Crate | 定位与职责 | 依赖约束 |
| --- | --- | --- |
| `crates/harnix-plugin` | 清单解析与校验、Capability 类型与策略求值、`plugins.lock.json` 编解码、声明式 UI Schema、L3 协议编解码、无头 `MockPluginHost` | 纯数据结构与协议，**禁止引入 `wasmtime`、渲染库和网络库**，`unsafe_code = "forbid"` |
| `crates/harnix-plugin-wasm` | `wasmtime` Engine/Store 封装、WIT 宿主绑定、Epoch 定时中断、内存/句柄限流 | 作为 `harnixd` 可选 feature（`wasm-plugins`，默认开启；极简离线构建可关闭） |
| `crates/harnix-protocol`（扩展） | 新增插件管理 RPC、声明式 UI 快照/增量更新、UI 动作回调与状态栏消息 | 沿用现有 `yamux` + protobuf v2 帧协议 |
| `crates/harnixd`（扩展） | `PluginHost` 管理安装、锁文件落盘和生命周期，`PluginScope` 负责回收，监督 L3 进程 | 复用 D65 平台后端，单独实现插件策略，接入工作区访问控制、D60 和审计 |
| `crates/harnix-desktop`（扩展） | 「设置 → 插件」管理界面、5 槽位与 14 类声明式原语原生渲染、故障降级卡片 | 渲染界面、采集交互并执行内置本地命令，不加载第三方代码 |
| `harnix-plugin-sdk`（后续对外） | 面向 Rust 插件作者的门面 crate（封装 WIT 绑定与 UI Builder），配套 `wit/` 与 `proto/harnix_plugin_v1.proto` | 仅对外 SDK 首发时按 D64 例外发布 |

### 2.3 四级承载层分工
一个外部包可以组合 L0、L2、L3。L1 随产品编译，外部清单不能声明 L1 入口。

| 层 | 适用内容 | 执行边界 |
| --- | --- | --- |
| L0 纯声明 | Skill、斜杠命令文本、角色和子代理模板、主题、语法查询 | 解析数据。模板不能自授工具权限 |
| L0 可执行声明 | 命令型 Hook、MCP Server、外部服务启动配置 | 解析时不启动。启用前单独确认，由宿主管理进程 |
| L1 内置模块 | 编辑器命令、字数统计等第一方功能 | 静态链接，按所在进程调用 Rust trait |
| L2 WASM 组件 | 工具、Hook、格式化、面板后端 | 独立 Store，只能经宿主函数访问外部资源 |
| L3 独立进程 | SVN、分析服务、其他语言编写的工具 | 运行在插件专用沙箱中，调用宿主协议 |

### 2.4 统一插件清单（`harnix-plugin.json`）
宿主读取根目录的 `harnix-plugin.json`，兼容 `.harnix-plugin/plugin.json`。同时存在时明确报错。必填字段为 `schema_version`、`id`、`name`、`version`、`api_version`、`capabilities` 和 `contributions`。空权限写成空数组。未知清单版本、非法路径、缺少所需能力声明时，报出文件名和字段路径。

下面的包只提供文本，P1a 就能验收。运行斜杠命令会生成提示词，后续动作仍走 Agent 的权限检查。

```json
{
  "schema_version": 1,
  "id": "acme.review",
  "name": "评审助手",
  "version": "1.0.0",
  "api_version": ">=1.0, <2.0",
  "capabilities": [],
  "contributions": {
    "skills": ["skills/"],
    "commands": ["commands/"],
    "roles": "roles.json"
  }
}
```

第二个示例只演示 SVN 的状态查询。提交和更新需要另外声明写权限、允许的子命令及适用的外联范围。示例包不能执行这两种操作。

```json
{
  "schema_version": 1,
  "id": "acme.svn-tools",
  "name": "SVN 状态面板",
  "version": "1.2.0",
  "api_version": ">=1.0, <2.0",
  "publisher": "acme-dev",
  "license": "Apache-2.0",
  "activation_events": [
    "onWorkspaceContains:.svn",
    "onCommand:svn.status",
    "onView:svn.panel",
    "onTool:svn_status"
  ],
  "capabilities": [
    { "resource": "vcs", "action": "read", "scope": ["workspace/**"] },
    { "resource": "proc", "action": "exec", "scope": ["svn"], "args_allow": ["status"] },
    { "resource": "agent", "action": "tool.register", "scope": ["svn_status"] },
    { "resource": "ui", "action": "panel", "scope": ["drawer_tab:svn.panel"] },
    { "resource": "ui", "action": "statusbar", "scope": ["statusbar_item:svn.branch"] }
  ],
  "contributions": {
    "skills": ["skills/"],
    "config_schema": "config.schema.json",
    "palette_commands": [
      { "id": "svn.status", "title": "刷新 SVN 状态", "handler": "process" }
    ],
    "tools": [
      { "name": "svn_status", "summary": "查询工作副本状态", "read_only": true, "handler": "process", "input_schema": "schemas/status.json" }
    ],
    "views": [
      { "id": "svn.panel", "slot": "drawer_tab", "title": "SVN", "handler": "process" },
      { "id": "svn.branch", "slot": "statusbar_item", "title": "SVN 状态", "handler": "process" }
    ]
  },
  "runtime": {
    "process": {
      "entry": "bin/harnix-svn-plugin",
      "args": [],
      "protocol": "protobuf-v1",
      "transport": "stdio",
      "sandbox_profile": "plugin"
    }
  },
  "dependencies": [
    { "id": "harnix.vcs-common", "version": "^1.0" }
  ]
}
```

- 纯声明贡献还可包含 `agents`、`themes` 和高亮查询。`hooks`、`mcp_servers` 引用单独配置。需要回调的贡献用 `handler` 选 `wasm` 或 `process`，必须能找到对应入口。`runtime.wasm` 指明 `entry`、`memory_limit_mb`、`timeout_ms`，只能收紧宿主上限。运行时注册也必须在清单允许的范围内。
- 命令、工具、Skill、角色、子代理和视图的内部键由插件 ID、类型、本地名组成。对外显示 `<plugin_id>:<name>`，短名只在无歧义时使用。内置保留名禁止覆盖。适配器负责把内部键映射为各子系统接受的名字，检查长度、字符和冲突，并保留反向映射。
- 启动时只建目录和占位项。激活事件使用包内本地名，命中后先查授权，再启动对应运行时。工具名称、摘要和输入 Schema 在激活前即可查询。`read_only` 只作提示，实际操作由宿主核对。
- 入口、资源、Schema 和脚本必须位于已核验的包内。配置仅允许 `${HARNIX_PLUGIN_ROOT}`、`${WORKSPACE_ROOT}`，按字段限制根目录。展开后校验真实路径，拒绝越界和符号链接逃逸。工作区路径不能用作插件入口。
- 依赖按有向无环图排序，逐个核验来源、版本和授权。缺失、循环、同 ID 来源冲突、版本区间无交集均拒绝激活。插件不能继承依赖的权限。升级检查 `api_version` 和所需接口。1.0 前破坏性变更附迁移说明，之后兼容前两个次版本（FR-B5/B6）。

## 3. 来源信任、授权和隔离

### 3.1 从哪里安装，如何更新

宿主根据安装来源和管理员策略确定信任类别。清单里的 `publisher`、插件名和界面徽章只用于展示。Git、离线包和 Registry 都可能分发官方包，换一种传输方式不能降低该来源的要求。

| 来源 | 首次安装与加载 | 版本变更 |
| --- | --- | --- |
| 官方 | 使用官方信任公钥验证发行签名，拒绝缺失或无效签名 | 新版本重新验签 |
| 企业 | 管理员配置来源及可信公钥，拒绝未配置、签名缺失或不匹配的包 | 按当前企业策略重新验签 |
| 第三方 Git、离线包、独立索引 | 在策略允许时，展示规范来源、版本、内容摘要和权限供用户确认。Git 另锁定具体提交 | 必须主动更新，展示来源、内容、依赖和能力差异 |
| `link:` 开发目录 | 用户在当前工作区显式开启开发模式并选择目录。单独存放开发授权 | 重新读取、校验和激活，不能沿用发行包授权。退出开发模式即停用 |

管理员可用 `plugins.require_signature` 收紧第三方来源策略。项目配置不能关闭验签、启用开发模式或指定信任公钥。强制验签时，开发模式也不能豁免。任何来源提供了签名却无法验证时都拒绝加载，不能回退为未签名安装。

签名覆盖插件 ID、版本和内容摘要，验签使用宿主信任库。下载后先在临时目录校验，锁定实际加载的文件集。按规范相对路径排序，摘要覆盖路径、文件类型、可执行位和内容，排除单独保存的签名和宿主生成的缓存。归档和 Git 目录使用同一套计算规则。每次加载核对锁定记录。摘要不符时停止加载，用户主动更新或重载才可生成新记录。`link:` 也从核验后的只读副本加载，不能直接执行随时可变的目录内容。

### 3.2 每次调用如何鉴权

`CapabilityGate` 按资源、动作和范围判断。下表用 `资源.动作` 简写清单中的两个字段。具体许可只适用于声明的路径、程序、参数、域名、事件或视图。缺少声明、范围为空或无法识别时拒绝。

| 操作 | 授权方式 |
| --- | --- |
| 纯文本、`ui.panel`、`ui.statusbar`、`config.read`、`events.subscribe` | 启用时列出，仅限自身配置、指定槽位和白名单事件。事件载荷仍按读取权限过滤 |
| `fs.read`、`vcs.read`、`lsp.query`、`agent.tool.register`、`agent.context` | 可在安装卡片逐项选择，撤销后立即停止相关访问 |
| `fs.write`、`fs.delete`、`proc.exec`、`net.fetch`、`vcs.write`、`hook.intercept`、`agent.spawn` | 默认关闭。需要用户显式授权，具体操作仍遵守审批规则。无头模式遇到 `ask` 按 `deny` 处理 |

命令面板、快捷键、插件 UI、Agent 工具、Hook、后台事件和 CLI 都使用以下规则。

1. 服务端从已认证连接或宿主签发的任务上下文取得调用者、工作区、插件来源和实例代次。客户端或插件自报的身份不能替代这些信息。
2. 先检查[工作区控制权](protocol.md)。读操作限当前订阅和读取范围。写入要持有对应路径的许可。命令、Agent 等无法限定路径的操作需要整个工作区的许可。旁观窗口不能借插件发起写入、启用、升级或授权。全局安装策略由宿主用户或管理员管理。
3. 取清单、用户实际授予的权限、工作区策略、调用方权限和当前 Agent 限制的交集。由一个插件转调另一个时保留发起者的限制。没有有效调用者的后台事件只能执行获准的只读操作。工作区信任、插件授权和 MCP 信任分别检查。
4. 规范化路径、命令参数、工作目录和目标域名。Hook 改写参数后重新鉴权。执行前按 D67 核对最终动作与审批令牌。审批期间不占写许可，确认后重查控制权、代次和授权，取得写许可并持有到实际操作结束。控制权不足时返回 `WORKSPACE_READ_ONLY`。
5. 写前保存快照，失败即停止。安装、来源变化、授予、撤销、高风险操作与拒绝结果按 D67 脱敏后进入加密审计链，可按工作区、插件和请求编号检索。

`CapabilityGrant` 绑定用户、工作区、规范来源、插件 ID、内容摘要、能力与范围。用户级目录保存授权，项目里的 `.harnix/plugins.json` 仅可推荐插件，打开项目时不下载、不启用、不授权。

- 同来源主动升级时，按新摘要重新签发仍有效且范围未扩大的许可，保留用户此前的拒绝。新增或扩大部分必须重新确认。无法证明范围缩小时按扩大处理。来源、发布者信任身份或执行入口类型变化时重新确认，不按同名插件继承。
- 开发目录内容变化后独立确认新摘要下的可执行权限。旧摘要的授权不能直接用于新代码。停用和撤销优先于正在准备的升级，切换前重查最新授权。
- 撤销时先使授权失效，拒绝排队请求，取消在途宿主调用并停止受影响的进程。无法取消的外部操作标记为结果待核实，保留写许可直至确认结束。已完成的外部提交不会因撤销权限而自动回滚。

### 3.3 各层的执行限制

- **L0** 解析时限制文件大小、文件数和总大小。提示词与模板经 `sanitize_instruction_text` 处理。命令型 Hook 需要 `hook.intercept` 和对应的 `proc.exec`。MCP 配置交给 `McpManager`，按 D46 校验配置和程序指纹。授权不足时只禁用相关贡献，不能启动进程。
- **L2** 每个实例独立使用一个 Store。默认内存 64 MiB，最多 256 MiB，句柄上限 1,024。不给默认 WASI 文件系统或 Socket。所有 I/O 通过 WIT 调用宿主。60 秒内连续 3 次陷阱或超时进入 `Faulted`。
- **L3** 复用 D65 的平台后端，新增插件专用策略。只读开放已核验的程序和必要运行库。写入限用户、工作区、插件和来源隔离的私有目录。默认不挂载工作区，不开放网络和创建子进程的权限。使用 `build_scrubbed_env` 清理环境。插件不得指定更宽松的沙箱配置。
- **宿主代办** 文件读写、运行程序和网络请求逐次经过 `CapabilityGate`。授予 `net.fetch` 只允许调用宿主网络接口。按 D60 校验数据出端模式、域名、解析后的地址与每次重定向，`LocalOnly` 拒绝外网。凭据由宿主代用，插件不能读取宿主凭据、审计密钥、SSH 私钥和环境密钥。
- **平台验收** 现有 Agent 命令沙箱可能开放工作区写入和创建子进程，不能直接套用。Linux、macOS、Windows 分别验证读、写、网络和子进程限制。无法满足时拒绝启动相应程序，明确报告缺少哪项隔离。Agent 的无沙箱设置不适用于插件。

## 4. 实例、协议和 Agent 集成

### 4.1 生命周期和热重载

安装记录按用户保存，启用范围按工作区保存。`Installed` 表示已安装，`Loaded` 表示声明和占位项可用，`Active` 表示对应运行时已激活。纯声明包停在 `Loaded` 即可用。停用后回到 `Installed`，卸载才删除安装记录。策略收紧进入 `Suspended`，连续故障进入 `Faulted`。恢复时重新核验再激活。

每个工作区内的插件实例拥有一个 `PluginScope`。它登记命令、键位、工具、Skill、Hook、监听、视图、Store、进程、在途请求与取消句柄。宿主生成 `instance_id` 和递增的 `generation`。重启后使用新的实例 ID。工具、回调、事件、UI 与后台任务都要关联这两个值。

1. 在独立目录准备候选版本，校验来源、依赖、能力差异和接口。候选实例只能暂存注册项，禁止外部写入、启动服务和发布事件。
2. 初始化失败时清理候选，保留原路由、锁文件和有效授权。原版本若已被撤销或不再可信，则保持停用。
3. 切换前停止接收旧实例的新调用。等待在途写操作结束，取消可取消任务，超时且无法确认结果时暂停切换。再次检查授权和工作区状态。
4. 将候选版本、工作区授权和注册目录写入同一批次。原子切换当前批次后才对外发布。重启时只恢复最后一次完整提交。不同工作区分别切换，旧版本在最后一个使用它的实例退出前保留。
5. 切换后按逆序回收旧作用域，清除旧工具及键位绑定，广播新的命令目录和视图快照。旧代次的调用及迟到回调一律拒绝。停用和卸载采用相同的回收流程。依赖仍在使用时列出依赖方，不能静默拆除。

### 4.2 统一命令目录和分端执行

现有 [ModuleHost](../../crates/harnix-workspace/src/modules.rs) 在桌面端持有内置模块，字数统计依赖当前 `EditorDocument`。保留本地调用。[CommandSpec](../../crates/harnix-workspace/src/commands.rs) 的静态字符串和固定翻译键只适合内置命令。新增支持动态字符串的目录项，记录全名、来源、标题、菜单、默认键位、执行位置和所属实例。

| 执行位置 | 谁能注册 | 调用过程 |
| --- | --- | --- |
| `client` | 桌面端内置模块 | 当前窗口执行编辑器和视图操作。涉及磁盘时仍按工作区协议申请许可 |
| `server` | 服务端模块或已启用的插件 | 客户端发送命令全名、参数、请求编号和目标代次，`harnixd` 鉴权后分发 |

插件不能声明任意客户端代码。命令面板和键位共用一份目录。用户改绑优先，冲突要提示，注销时按所属实例删除并恢复此前绑定。目录更新携带版本，断线后重新拉取。

`PluginHost` 将 L0 资源接入 `SkillCatalog`、斜杠命令、子代理、角色、主题、Hook 和 MCP 管理器。非保留短名优先使用工作区本地声明，再查插件和内置默认值。插件间冲突须使用全名。解析短名不转移授权。

### 4.3 L2 组件接口

WASM 计算使用有并发上限的执行池。Epoch 每 10ms 推进一次，单次调用默认限时 5 秒。宿主在分派时生成统一截止时间，将剩余时间传给文件、HTTP、命令和 UI 请求。排队、等待与执行共用预算。到期后取消 I/O、清理子进程，拒绝迟到结果。宿主同时限制批量请求数、返回字节数和每实例并发数。

[Wasmtime 的 Epoch](https://docs.wasmtime.dev/api/wasmtime/struct.Config.html#interaction-with-blocking-host-calls)只能中断正在执行的 WASM 指令。已经开始的 [Tokio 阻塞任务](https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html)也不能靠丢弃句柄停止。宿主函数优先使用可取消的异步调用，不能无限等待阻塞函数返回。

以下 [WIT](https://github.com/WebAssembly/component-model/blob/main/design/mvp/WIT.md) 定义公共接口和三个绑定示例。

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
    record ui-action {
        view-id: string,
        revision: u64,
        request-id: string,
        action-id: string,
        form-values: list<kv>,
        selected-ids: list<string>,
    }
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

interface tools {
    use types.{tool-call, tool-output};
    invoke-tool: func(req: tool-call) -> result<tool-output, string>;
}

interface commands {
    run-command: func(cmd-id: string, args-json: string) -> result<string, string>;
}

interface context {
    resolve-context: func(query: string) -> result<string, string>;
}

interface hooks {
    use types.{hook-event, hook-decision};
    on-hook: func(ev: hook-event) -> result<hook-decision, string>;
}

interface events {
    use types.{host-event};
    on-events-batch: func(batch: list<host-event>);
}

interface views {
    use types.{ui-action};
    on-ui-action: func(act: ui-action) -> result<_, string>;
}

world harnix-plugin-v1 {
    import host-workspace;
    import host-exec;
    import host-ui;
    import host-storage;
    export activate: func() -> result<_, string>;
    export deactivate: func();
}

world tool-plugin {
    include harnix-plugin-v1;
    export tools;
}

world full-plugin {
    include tool-plugin;
    export commands;
    export context;
    export hooks;
    export events;
    export views;
}
```

- `activate` 和 `deactivate` 必须提供。SDK 按贡献组合接口。纯工具插件选 `tool-plugin`，完整示例选 `full-plugin`。宿主按清单检查每个需要的导出，不能把同一个 world 中的必需导出当作可选项。
- 导入宿主接口不授予权限。`propose-edit` 经宿主走待审补丁、写前快照和逐文件撤销。外部命令造成的副作用单独记录。`run-allowed-command` 和 `http-fetch` 遵守第 3.2 节的授权规则和本节的截止时间。
- 服务端先校验 UI 消息外层的连接、工作区和实例信息，再把必要字段交给 `ui-action`。宿主保存调用上下文，插件不接触连接凭据。

### 4.4 L3 传输、兼容与进程监管

- 默认使用 `stdio`。标准输入和标准输出保留为双向原始字节流，标准错误单独采集。现有 [BackgroundSandboxProcess](../../crates/harnix-agent/src/sandbox/policy.rs) 会合并日志并转换为文本，不能直接承载二进制帧。平台后端需要提供独立的读写管道。常驻服务可选本地 UDS 或 Windows Named Pipe，连接须绑定已启动的实例。
- `protobuf-v1` 在 `yamux` 子流上发送带长度前缀的 protobuf 消息。`jsonrpc-2.0` 使用清单选定的 `Content-Length` 或 NDJSON 分帧。两端不得靠猜测切换格式。兼容模式不进输入和滚动路径。
- 首次握手协商协议版本、插件 API 版本、接口集和消息大小。协议无交集、缺必需接口或实例不符时拒绝激活。两种协议共用请求编号、截止时间、取消、错误码和 WIT 的操作语义。大文件与差异分块发送，限制在途字节和队列长度。超限拒绝，慢客户端回退到快照。
- 每 15 秒探活。异常退出按 1、3、10 秒退避，60 秒内连续崩溃 3 次立即熔断。保留最近 4 KiB 脱敏错误日志。重启分配新实例，不自动重放提交、写入等有副作用的请求。
- LSP、DAP、MCP 仍由 `harnixd` 原生管理器托管。清单声明或运行时返回的启动建议都要重新检查来源、程序、参数与权限。插件不能借服务管理器直接执行命令。

### 4.5 Agent 接入

1. 把清单中的工具登记到 [ToolSearch](../../crates/harnix-agent/src/runtime/tool_search.rs)。提示词只带名称和摘要，需要时加载完整 Schema。活跃会话按目录版本更新缓存。已经发给模型的旧工具描述无法撤回，真正调用前必须重查实例和授权。
2. 支持 `PreToolUse`、`PostToolUse`、`UserPromptSubmit`、`PreCompact`、`Stop`。会影响当前调用的拦截型 Hook 必须等待决定，使用单独的短超时。拒绝优先，超时不能当作允许。纯通知异步投递。
3. 支持 D24 角色与 `@<plugin_id>:<query>` 上下文。返回内容标明来源并限制大小。角色、提示词和工具结果不能当成权限授予。
4. 文件保存、诊断变化、Git HEAD 变更、会话开始和空闲等通知在服务端按工作区和实例隔离，150ms 去抖后批量投递。停用时清空队列，重载后旧事件不能交给新实例。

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

### 5.3 按钮和表单能做什么

- `open_file { path, line }` 只能打开当前工作区允许访问的文件。`copy_text { text }` 由用户在当前窗口点击后执行。
- `send_to_agent { prompt }` 先展示来源和提示词，由用户确认发送。`run_command { command_id, args }` 只允许目标命令明确开放的插件入口，按最终动作重新检查权限。按钮不能代替审批，不能调用授权、凭据管理等宿主专用入口。
- 表单、临时弹窗、通知、焦点和选择状态默认仅属于当前连接。共享视图只含允许所有订阅者查看的数据。Agent 工具卡片还受会话可见范围限制。Markdown 禁止脚本和自动外联。

### 5.4 同步、重连和过期操作

[客户端协议](protocol.md)负责连接鉴权、工作区订阅和控制权。`harnixd` 校验外层身份，再分发动作。

| 消息 | 字段和处理 |
| --- | --- |
| 公共标识 | `workspace_id`、`plugin_id`、`instance_id`、`generation`、`view_id`、`revision`。个人视图还绑定服务端分配的 `client_id`。视图版本与工作区文件版本分开计数 |
| `UiViewSnapshot` | 附带完整控件树与可见范围。新订阅、重连或实例切换时先发快照。客户端丢弃旧实例的树和表单 |
| `UiViewPatch` | 附带 `base_revision` 和按稳定 `key` 标识的操作。仅在实例和基线都匹配时应用。缺帧、乱序或合并后无法连续应用时重取快照 |
| `UiAction` | 附带 `request_id`、`action_id`、`form_values`、`selected_ids`。按已验证连接定位用户，核对视图版本、控件状态和字段。旧实例、旧版本或越权操作不得执行 |

写操作在宿主登记请求编号、发起者、实例和动作摘要。重复请求只返回已知结果或处理状态。相同编号配不同内容时拒绝。连接变化后重新订阅并查询原请求状态，结果未知时不能自动重发。过期的审批必须重新发起。

输入、滚动和悬停都在客户端处理。提交、选择变化或搜索框 300ms 去抖后才发送动作。宿主按视图和可见范围每 33ms 合并更新，最多 1,000 个可见节点，每帧不超过 256 KiB。超限时分页或拒绝，不能截断半个控件树。插件超时、崩溃或熔断只影响自己的槽位，显示错误摘要和日志、重载入口。

## 6. 多源分发、配置治理、无头测试与落地路线

### 6.1 安装来源和锁文件

- Git 支持 `github:owner/repo#tag` 和 Git URL。用户主动检查、安装或更新时才访问远端。按原 ref 解析提交，同仓库按目标子目录判断变化。检查缓存不得改写已安装提交。
- `link:/abs/path` 指向宿主所在机器上的开发目录。重载时按第 3.1 节重新核验。SSH 开发时在远端解析路径。
- 离线包支持 `.hpx` 和 `.tar.gz`。P1b 计划让两个扩展名共用受限的 gzip 压缩 tar 格式。拒绝绝对路径、越界、重名、链接与特殊文件。
- 静态 Registry JSON 提供 ID、版本、来源、摘要和可选签名。下载后核对实际内容。索引里的徽章和签名状态不能替代宿主验签。

宿主用户管理 `~/.harnix/plugins.lock.json`。P1b 按不可变记录号保存多个安装版本。记录包含插件及依赖的精确版本、规范来源、Git 提交与子目录（如适用）、内容摘要和验签信息，不放凭据或授权。工作区按批次选择记录并单独保存授权。切换、回退、迁移和撤销的详细规则见[落地方案第 7 节](../superpowers/specs/2026-12-27-plugin-system-rollout-design.md#7-p1b-分发更新与回退)。

以下格式 1 的示例用于 P0 契约测试和 P1b 迁移输入。每个 ID 只有一条记录，不能直接覆盖它来实现升级。摘要和提交号仅用于说明格式。

```json
{
  "schema_version": 1,
  "plugins": {
    "acme.review": {
      "version": "1.0.0",
      "source": {
        "kind": "git",
        "url": "https://example.org/acme/review.git",
        "ref": "v1.0.0",
        "commit": "0123456789abcdef0123456789abcdef01234567"
      },
      "content_sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
      "signature_status": "none",
      "installed_ms": 1798270000000
    }
  }
}
```

### 6.2 配置和管理

插件配置按用户、项目、工作区依次合并。按插件 ID 隔离配置，使用包内 `config_schema` 验证每层和最终结果，错误定位到来源、文件和字段。来源策略、信任公钥、开发模式、启用状态、授权和凭据不得从项目配置合并。凭据由宿主按用户、插件来源和工作区隔离保存。

| `harnix plugin` 子命令 | 作用 |
| --- | --- |
| `list`、`inspect <id>` | 查看来源、版本、作用范围、当前实例和错误 |
| `add <source>`、`remove <id>`、`update [id]`、`rollback <id>` | 预览安装、卸载、升级和回退。用 `update --check` 只查更新，展示依赖和权限差异 |
| `enable <id>`、`disable <id>`、`reload <id>` | 管理目标工作区内的实例 |
| `grant <id> <cap> --scope <scope>`、`revoke <id> <cap> --scope <scope>` | 调整目标工作区的授权。无法确定工作区时拒绝执行 |
| `new <dir>`、`check <dir>`、`pack <dir>` | 创建纯声明包模板、静态检查、可复现打包。均不安装、不激活、不运行包内程序 |

桌面端「设置 → 插件」展示内置模块和外部插件的来源、运行位置、状态、资源用量、重启次数和日志。支持从 Git、本地目录和离线包安装，按作用域调整权限，按 Schema 编辑配置。CLI 与桌面端共用服务端管理接口和审计规则。

### 6.3 无头验收

`harnix-plugin` 提供 `MockPluginHost` 和固定输入，覆盖清单、授权、状态切换、事件去重、工具调用和 UI 快照。`check` 验证静态文件、路径、名称、依赖和契约。运行时验收另由 CI 在隔离环境中执行，实测系统沙箱、超时、取消、崩溃回收和冷启动。模拟宿主的结果不能替代平台实测。

### 6.4 分阶段实施和验收

各阶段依赖见[落地方案](../superpowers/specs/2026-12-27-plugin-system-rollout-design.md)。P0、P1a 的 14 项任务和 P1b 的 9 项计划见[插件系统开发任务](../superpowers/plans/2026-12-27-plugin-system-tasks.md)。

| 阶段 | 交付 | 通过条件 |
| --- | --- | --- |
| P0 | 清单、权限、实例和协议契约 | 解析两份清单、锁文件和 WIT。拒绝非法作用域、缺失导出、循环依赖、无效签名和过期代次。证明旁观连接不能写入 |
| P1a | 本地纯声明包、动态命令目录、L1 适配 | 将评审助手从本地目录复制到已核验的安装目录，使用 Skill、命令和角色。补测主题切换、键位冲突和停用恢复。不能启动 Hook 或 MCP |
| P1b | 多版本分发、开发链接、离线包、静态索引、管理界面、CLI 和作者工具 | [B01–B09](../superpowers/plans/2026-12-28-plugin-p1b-distribution.md)。双工作区独立升级和回退，模拟断电、来源变化、撤销与升级并发、热重载后旧回调到达。旧授权不能跨来源复用 |
| P1c | 可执行声明、专用隔离策略和审计 | 各平台实测禁读写、禁外联、禁拉起子进程。单独授权 Hook 与 MCP，撤销后停止。隔离无法建立时拒绝启动 |
| P2 | 声明式 UI 和客户端同步 | 先由内置测试模块提供一个真实面板，跑通双窗口只读、控制权交接、重连补快照和重复点击。再覆盖 5 个槽位、14 类控件、深浅主题、输入和滚动 60fps |
| P3 | WASM 宿主、工具、Hook 和内部 Rust SDK | 纯工具组件与完整组件都能加载。死循环、超内存、阻塞宿主调用分别受限，熔断后主服务可用。冷启动 <100ms |
| P4 | L3 双协议、进程监管和首版 SVN 插件 | 两种协议通过同一组取消、错误和重连用例。异常进程能回收并熔断，冷启动 <500ms。先跑通 status、完整 diff、log、commit，再按 FR-D6/D7 验收全部首版命令 |

对外 SDK 发布、官方 Registry、第三方格式导入和 Web 渲染器后续单独排期。P3 的内部 SDK 不发布到 crates.io。
