# 系统架构与选型（技术）

这里装总结构：客户端和服务端怎么分工（客户端只渲染和采集输入，文本输入是明文写出的例外）、进程有哪几种、技术选型为什么这么定、风险在哪。先说清两个词：无头运行是没显示器也能跑；不变量是改代码时不许破的规矩。

## 3.1 系统分层

~~~mermaid
flowchart TB
    subgraph CL["客户端层 Clients"]
        D1["桌面客户端<br/>Rust + rune（备选 GPUI）<br/>Windows / Linux / macOS"]
        M1["移动 Web/PWA 客户端<br/>响应式视图（V1）"]
        M2["原生移动客户端<br/>SwiftUI / Compose（V2）"]
        M3["HarmonyOS 客户端（V2 候选，V1 不交付）<br/>ArkTS / ArkUI"]
    end

    subgraph SRV["IDE Server 层（无头 Rust 进程 harnixd）"]
        BUS["协议层 / 事件总线"]
        WS["工作区与会话"]
        PH["内部模块装配<br/>V1 L1 静态模块（L2/L3 入 V2）"]
        AR["Agent 运行时<br/>Supervisor + 专家池"]
        LSC["LSP 客户端"]
        DBG["DAP 客户端"]
        VC["Git"]
        PTY["PTY / 终端"]
        VFS["VFS 抽象"]
    end

    subgraph INP["同进程（V1 L1 内部模块）"]
        RP["Rust L1 内部模块"]
        WP["WASM 组件（V2）"]
    end

    subgraph EXT["宿主进程（Server 按各自标准协议监管）"]
        LSP["语言服务器<br/>rust-analyzer / tsserver / pylsp"]
        DAP["调试适配器<br/>lldb-dap / debugpy / jdwp"]
        MCP["MCP server（stdio）"]
        EPL["进程外 L3 插件（V2）"]
    end

    D1 --> BUS
    M1 --> BUS
    M2 --> BUS
    M3 --> BUS
    BUS --> WS
    WS --> PH
    WS --> AR
    WS --> LSC
    WS --> DBG
    WS --> VC
    WS --> PTY
    WS --> VFS
    PH --> RP
    PH -.->|"V2"| WP
    PH -.->|"V2"| EPL
    AR --> MCP
    LSC --> LSP
    DBG --> DAP
    AR --> DBG
    AR --> PTY
    AR --> VFS
~~~

**关键不变量**

1. 客户端不持有业务逻辑，所有工程级语义计算（LSP、Agent、沙箱、Git、审计）在 Server。**文本输入与前端编辑缓冲为显式分层**：IME 组合态（pre-edit、候选窗）由焦点窗口持有；**中小文件（<10MB）客户端持本地 rope 副本与本地 tree-sitter 增量高亮**，打字与上色零网络延迟，编辑 delta 按版本号异步发 `harnixd` 对账（基于 pending ops 变换，不粗暴回滚跳字）；**超大文件（≥10MB）切服务端按视口分块拉取**，客户端仅缓存视口 ±2 屏并降级高亮。
2. Server 必须能无头运行（无 GUI 环境可用），这是移动端与远程开发的共同前提。
3. 桌面端可本地模式运行：客户端拉起服务端子进程，Unix（Linux/macOS）本机和远端优先监听 `0600` 权限的 Unix Domain Socket，Windows 用 Named Pipe 或回环 TCP（带随机令牌），仍走同一协议（见 `docs/design/protocol.md`）；远程模式经系统 `ssh` 隧道把远端服务端端点映射到本地。
4. 所有跨端交互只有一条应用层多路复用协议（`yamux` + protobuf），不存在"本地路径"与"远程路径"两套实现。
5. **按键路径只做增量（v0.24 写死）**：单次键入在本地链路只允许行级增量布局 + 脏区重绘，禁止全量布局进 NFR-P5 路径；往返延迟实测归 M-1 第 4 轨。

### 轻量模式例外（D69）

完整模式下上面五条不变量不变，轻量模式是唯一明文例外：只打开一个文件、没带项目时，同一个 harnix 程序不起 harnixd，直接用进程内编辑器读写本地文件，没有协议和服务端，磁盘文件本身就是权威。**v0.37 统一**：轻量模式与完整模式共用同一套编辑器核心（文本模型、高亮、IME、布局、Markdown 渲染），只切换底层的 `DocumentBackend`（本地直写 vs `harnixd` 协议同步），不再写两套编辑器。

启动时在哪种模式，在客户端启动参数阶段定死：只带一个文件、没带项目目录、也没连远程时进轻量模式；带项目目录或显式 `--full` 进完整模式；显式 `--lite` 强制轻量。定完之后这一次运行里不中途切换，想用完整功能就存盘后重启（FR-A18）。强制 `--full` 只打开一个文件时，完整模式以空工作区启动并把该文件打开为当前文件；没有项目目录就没有工程级语言服务，编辑等单文件功能照常。一次带多个文件、没带项目时同样进轻量模式，多个文件各开一个标签。显式 `--lite` 带的是目录时直接报错退出并说明轻量模式只打开文件，不猜要打开哪个文件。

## 3.2 进程模型

| 进程 | 语言 | 生命周期 | 说明 |
| --- | --- | --- | --- |
| harnix（桌面客户端） | Rust + rune（备选 GPUI） | 用户会话 | GUI + 输入 + 中小文件本地副本高亮；本地模式下以子进程方式就近拉起 Server，Unix 走 UDS、Windows 走 Named Pipe/回环 TCP（仍走同一协议） |
| harnix（轻量模式） | Rust + rune（与完整模式同一二进制） | 用户会话（打开一个文件时） | 不拉起 harnixd；共用同一套编辑器核心直接读写本地文件，不加载插件、LSP、Agent、Git 和终端（D69 例外） |
| harnix-mobile | Swift / Kotlin（V2 原生） | 用户会话 | V1 不交付：V1 移动形态为 Web/PWA 响应式客户端（复用同一协议）；原生形态仍为纯视图，无插件、无 LSP、无调试器 |
| harnixd（IDE Server） | Rust | 可独立常驻 | 托管多个工作区（按工作区隔离各自 LSP/MCP/沙箱与信任域，彼此不交叉污染；后续若需进程级故障隔离，可按工作区拆出 worker 子进程） |
| 语言服务器 | 各自原生 | 由 Server 按工作区管理 | rust-analyzer、gopls、tsserver、pyright 等 |
| 调试适配器 | 各自原生 | 由 Server 管理 | lldb-dap、dlv、debugpy 等 |
| 进程外插件（V2） | 任意语言 | 由 Server 监管 | V1 不实装自定义 L3 宿主；V2 接入崩溃隔离与重启策略 |
## 3.7 技术选型清单

| 领域 | 选型 | 理由 | 风险 |
| --- | --- | --- | --- |
| 桌面 GUI | `rune`（消费 dev.N 快照）；`GPUI` 为原生备选 | GPU 渲染、headless 可驱动；Track 1 卡死可切换备选 | `rune` pre-release 且快更，见 D07/R1 |
| 参考实现 | opencode-rune（MIT） | client/server 分层、可嵌入 crates、组件与 headless 用法 | 与上游同源，需防"跟随式分叉" |
| 布局/排版 | rune 内置（Taffy / Parley） | 文本质量是编辑器命脉 | 上游绑定 |
| 文本模型 | 优先评估成熟纯数据结构 crate（如 `crop`），不合适再自写 rope | 现成 O(log N) 字节/行/UTF-16 换算，省掉重复造轮子 | 需通过 Track 2 全规格门控与 FR-C14 准入检查 |
| 语法高亮 | tree-sitter（中小文件客户端本地运行；大文件按规模降级） | 增量解析、打字上色不闪屏 | 超大文件需降级 |
| 异步运行时 | tokio | 统一 I/O 与多路复用 | 多线程模型需与渲染线程协调 |
| 协议与复用 | `yamux` + protobuf（大块用 `bytes` 分片） | 现成流控背压 + 跨端成熟代码生成，取消 Cap'n Proto | — |
| SSH | 系统 `ssh` 隧道优先（`russh` 降可选/V2） | 完整继承 `~/.ssh/config`、ProxyJump、硬件密钥 | 需处理系统 `ssh` 子进程生命周期与报错翻译 |
| 终端 | portable-pty / wezterm-term + Windows ConPTY | 跨平台 PTY 抽象 | Windows 行为差异 |
| 版本控制 | git2（libgit2）+ 必要时调 CLI | 结构化访问 + 覆盖长尾命令 | libgit2 与 git CLI 行为差异 |
| SVN | 官方 svn CLI 封装；V1 只探测系统 svn 并引导安装、不内置二进制（D37，见 [4.4.1](plugins.md)） | 全协议覆盖、行为一致、Agent 可直接调用 | 二进制分发风险已由「不内置」消解，余为引导成功率与状态扫描性能，见 R22 |
| LSP / DAP | 自研客户端（D42） | 需与调试会话、Agent 上下文、角色路由打通 | 生态兼容工作量 |
| Provider 适配层 | 自研（D41） | 统一语义层须处理推理内容 / 工具调用 / 流事件差异 | 现成 Rust 抽象库均不满足 D13 |
| 全文检索 | ripgrep 进程外（V1，D47）；自研 trigram 倒排索引入 V2 | ripgrep 保证覆盖率与正确性 | V1 只一个第三方二进制（ripgrep）；V2 索引另行评估，见 R31/R32 |
| 项目级指令 / MCP | Markdown 指令文件 + MCP stdio 客户端 | Agent 生态入口 | 仓库内容注入需过滤，见 NFR-S |
| WASM（V2） | wasmtime + Component Model | V2 再接入跨语言纯计算插件；V1 不投入 | 边界调用开销 |
| Agent 沙箱与本地代理 | 摘录复用 `openai/codex`（`codex-linux-sandbox` / `.sbpl` / `windows-sandbox-rs` / `codex-network-proxy`，Apache-2.0） | 现成三平台沙箱与代理，叠加 D66 只读包缓存、置于 `SandboxBackend` 适配层后（见 [3.10](reuse-research.md)） | 需定期同步上游安全修复，Linux 依赖 `bwrap` |
| Agent 工具协议 | 兼容 MCP | 复用外部工具生态 | MCP 语义与内核能力模型需对齐 |
| 凭据 | OS keychain + 加密文件回退 | 不落明文 | Linux 无 keyring 需降级 |
| Markdown | pulldown-cmark（GFM）+ HTML 消毒 | CommonMark 兼容 + 安全 | 消毒规则需覆盖 XSS 面 |
