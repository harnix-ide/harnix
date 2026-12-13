# 系统架构与选型（技术）

这里装总结构：客户端和服务端怎么分工（客户端只渲染和采集输入，文本输入是明文写出的例外）、进程有哪几种、技术选型为什么这么定、风险在哪。先说清两个词：无头运行是没显示器也能跑；不变量是改代码时不许破的规矩。

## 3.1 系统分层

~~~mermaid
flowchart TB
    subgraph CL["客户端层 Clients"]
        D1["桌面客户端<br/>Rust + rune<br/>Windows / Linux / macOS"]
        M1["移动 Web/PWA 客户端<br/>响应式视图（V1）"]
        M2["原生移动客户端<br/>SwiftUI / Compose（V2）"]
        M3["HarmonyOS 客户端（V2 候选，V1 不交付）<br/>ArkTS / ArkUI"]
    end

    subgraph SRV["IDE Server 层（无头 Rust 进程 harnixd）"]
        BUS["协议层 / 事件总线"]
        WS["工作区与会话"]
        PH["插件宿主"]
        AR["Agent 运行时<br/>Supervisor + 专家池"]
        LSC["LSP 客户端"]
        DBG["DAP 客户端"]
        VC["Git"]
        PTY["PTY / 终端"]
        VFS["VFS 抽象"]
    end

    subgraph INP["同进程"]
        RP["Rust 原生插件"]
        WP["WASM 组件插件"]
    end

    subgraph EXT["宿主进程（Server 拉起并监管）"]
        LSP["语言服务器<br/>rust-analyzer / tsserver / pylsp"]
        DAP["调试适配器<br/>lldb-dap / debugpy / jdwp"]
        EPL["进程外插件<br/>任意语言"]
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
    PH --> WP
    PH --> EPL
    LSC --> LSP
    DBG --> DAP
    AR --> DBG
    AR --> PTY
    AR --> VFS
~~~

**关键不变量**

1. 客户端不持有业务逻辑。客户端只做"渲染 + 采集输入"，所有语义计算在 Server。**文本输入为显式例外（v0.24）**：IME 组合态（pre-edit、候选窗位置）须由焦点窗口持有，另加视口文档片段缓存与乐观回显，属渲染状态而非业务逻辑；服务端为文档权威，客户端乐观结果待确认后对账、冲突以服务端为准（回滚抖动补偿见 FR-C3 约束）。
2. Server 必须能无头运行（无 GUI 环境可用），这是移动端与远程开发的共同前提。
3. 桌面端可本地模式运行：客户端拉起服务端子进程，本机所有客户端统一走回环 TCP 并仍用同一协议（见 `docs/design/protocol.md`），以保证本地延迟与一致性；远程模式则 Server 在远端并走 SSH 通道。
4. 所有跨端交互只有一条协议，不存在"本地路径"与"远程路径"两套实现。
5. **按键路径只做增量（v0.24 写死）**：单次键入在本地链路只允许行级增量布局 + 脏区重绘，禁止全量布局进 NFR-P5 路径；乐观回显先行、异步对账，往返延迟实测归 M-1 第 4 轨，超标先改路径算法再谈数字。

### 轻量模式例外（D69）

完整模式下上面五条不变量不变，轻量模式是唯一明文例外：只打开一个文件、没带项目时，同一个 harnix 程序不起 harnixd，直接用进程内编辑器读写本地文件，没有协议、没有服务端那一份文档，文件本身就是权威。完整的本地模式和远程模式仍走同一条协议。

启动时在哪种模式，在客户端启动参数阶段定死：只带一个文件、没带项目目录、也没连远程时进轻量模式；带项目目录或显式 `--full` 进完整模式；显式 `--lite` 强制轻量。定完之后这一次运行里不中途切换，想用完整功能就存盘后重启（FR-A18）。强制 `--full` 只打开一个文件时，完整模式以空工作区启动并把该文件打开为当前文件；没有项目目录就没有工程级语言服务，编辑等单文件功能照常。一次带多个文件、没带项目时同样进轻量模式，多个文件各开一个标签。显式 `--lite` 带的是目录时直接报错退出并说明轻量模式只打开文件，不猜要打开哪个文件。

## 3.2 进程模型

| 进程 | 语言 | 生命周期 | 说明 |
| --- | --- | --- | --- |
| harnix（桌面客户端） | Rust + rune | 用户会话 | GUI + 输入；本地模式下以子进程方式就近拉起 Server，全部本机客户端统一走回环 TCP（与 3.1 不变量 3 一致，仍走同一协议） |
| harnix（轻量模式） | Rust + rune（与完整模式同一二进制） | 用户会话（打开一个文件时） | 不拉起 harnixd；进程内直接读写本地文件，只加载编辑器和 Markdown 渲染（D69 例外） |
| harnix-mobile | Swift / Kotlin（V2 原生） | 用户会话 | V1 不交付：V1 移动形态为 Web/PWA 响应式客户端（复用同一协议）；原生形态仍为纯视图，无插件、无 LSP、无调试器 |
| harnixd（IDE Server） | Rust | 可独立常驻 | 工作区、插件宿主、Agent、LSP/DAP/VCS/PTY |
| 语言服务器 | 各自原生 | 由 Server 管理 | rust-analyzer、tsserver、pylsp 等 |
| 调试适配器 | 各自原生 | 由 Server 管理 | lldb-dap、debugpy、jdwp 等 |
| 进程外插件 | 任意语言 | 由 Server 监管 | 崩溃不影响 Server；重启策略可配 |
## 3.7 技术选型清单

| 领域 | 选型 | 理由 | 风险 |
| --- | --- | --- | --- |
| 桌面 GUI | rune（上游 dev.N 快照，不锁 rev） | GPU 渲染、单 draw call、headless 可驱动 | pre-release 且快更，见 R1 / R16 |
| 参考实现 | opencode-rune（MIT） | client/server 分层、可嵌入 crates、组件与 headless 用法 | 与上游同源，需防"跟随式分叉" |
| 布局/排版 | rune 内置（Taffy / Parley） | 文本质量是编辑器命脉 | 上游绑定 |
| 文本模型 | 自研 rope + 树形数据结构 | 大文件编辑性能 | 算法可借鉴 GPUI（Apache-2.0），需法务确认 |
| 语法高亮 | tree-sitter | 增量解析、多语言统一 | 超大文件需降级 |
| 异步运行时 | tokio | 统一 I/O 与多路复用 | 多线程模型需与 rune 渲染线程协调 |
| 协议序列化 | protobuf（Cap'n Proto 可选） | 跨五端代码生成成熟 | — |
| SSH | russh（D43）+ 自研多路复用 | 需可控的 channel 复用 | 需自研的部分较多，过 M-1 第 3 轨门控（D59） |
| 终端 | portable-pty / wezterm-term + Windows ConPTY | 跨平台 PTY 抽象 | Windows 行为差异 |
| 版本控制 | git2（libgit2）+ 必要时调 CLI | 结构化访问 + 覆盖长尾命令 | libgit2 与 git CLI 行为差异 |
| SVN | 官方 svn CLI 封装；V1 只探测系统 svn 并引导安装、不内置二进制（D37，见 [4.4.1](plugins.md)） | 全协议覆盖、行为一致、Agent 可直接调用 | 二进制分发风险已由「不内置」消解，余为引导成功率与状态扫描性能，见 R22 |
| LSP / DAP | 自研客户端（D42） | 需与调试会话、Agent 上下文、角色路由打通 | 生态兼容工作量 |
| Provider 适配层 | 自研（D41） | 统一语义层须处理推理内容 / 工具调用 / 流事件差异 | 现成 Rust 抽象库均不满足 D13 |
| 全文检索 | ripgrep 进程外（V1，D47）；自研 trigram 倒排索引入 V2 | ripgrep 保证覆盖率与正确性 | V1 只一个第三方二进制（ripgrep）；V2 索引另行评估，见 R31/R32 |
| 项目级指令 / MCP | Markdown 指令文件 + MCP stdio 客户端 | Agent 生态入口 | 仓库内容注入需过滤，见 NFR-S |
| WASM | wasmtime + Component Model | 沙箱与可移植 | 边界调用开销 |
| Agent 工具协议 | 兼容 MCP | 复用外部工具生态 | MCP 语义与内核能力模型需对齐 |
| 凭据 | OS keychain + 加密文件回退 | 不落明文 | Linux 无 keyring 需降级 |
| Markdown | pulldown-cmark（GFM）+ HTML 消毒 | CommonMark 兼容 + 安全 | 消毒规则需覆盖 XSS 面 |
