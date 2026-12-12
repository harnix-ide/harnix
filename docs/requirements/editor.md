# 编辑器内核（需求）

本文件装编辑器要达到的效果（FR-C）：100MB 文件打开时间、滚动帧率、输入法组合态不能跳字或吞字、高亮和搜索的验收口径、首期四种语言的批次。文本结构、布局和输入对接的机制在 `docs/design/editor.md`，大文件渲染的成熟方案调研在 `docs/spikes/track2-large-file-rendering-research.md`。

先说清几个词：rope 是分块存文本的大树结构，在中间改字不用搬整篇；视口虚拟化是只画屏幕看得到的那几行；IME 是输入法，组合态是拼音还没上屏时悬在那里的那段字。

## 4.3 C. 编辑器内核

| FR | 需求陈述 | 验收口径 |
| --- | --- | --- |
| FR-C1 | 文本模型：rope、增量解析、大文件分块加载 | 100MB 单文件打开 <2s，不阻塞 UI |
| FR-C2 | 视口虚拟化渲染 | 10 万行文件滚动稳定 60fps（D11） |
| FR-C3 | 输入系统：IME 组合输入、多光标（基础）、括号匹配与补全；宏录制入 V2（与 6.1 一致，v0.23 修） | 中 / 日 / 韩输入法组合态下无光标跳动与吞字（与 M1 中日韩测试集统一，v0.27 修）；组合态全程在客户端、仅提交后文本同步，乐观回显与服务端确认冲突时以服务端为准并回滚无可见跳字 |
| FR-C4 | 语法高亮（tree-sitter，增量） | 编辑延迟不因高亮增加而劣化；超阈值自动降级 |
| FR-C5 | 文件树、多标签、工作区模型 | 与远程 / 本地工作区语义一致 |
| FR-C6 | LSP 客户端在 Server 侧托管 | 同一语言多项目共享一个语言服务器实例 |
| FR-C7 | 定义跳转 / 引用 / 重命名 / 悬停 | 跳转延迟 P95 <300ms（本地 Server） |
| FR-C8 | 诊断与代码动作 | 诊断与代码文本联动，终端 / 编辑器共享 |
| FR-C9 | 语言服务器生命周期管理（启动、崩溃重启、超时） | 崩溃自动重启且不阻塞编辑器 |
| FR-C10 | Markdown 渲染与预览 | CommonMark + GFM（表格、任务列表、代码块） |
| FR-C11 | 同源 Markdown 渲染：聊天、diff 说明、注释共用渲染器 | 三处渲染结果一致（同一渲染管线） |
| FR-C12 | 渲染安全：HTML 消毒、外链策略、图片策略 | 恶意 Markdown 不执行脚本；外链默认新窗口 + 无 referrer |
| FR-C13 | 全局搜索：全文检索 + workspace symbol | workspace symbol 复用 LSP；全文检索结果可定位到行列、支持正则与大小写敏感选项 |
| FR-C14 | 编辑器内核自研边界与依赖准入规则 | 核心（文本模型、增量布局、IME、渲染）自研；仅允许引入纯数据结构 / 算法类 crate，禁止引入含渲染、IO 或共享状态的 crate |
| FR-C15 | 全文检索实现路径（D47）：V1 只 ripgrep 进程外；自研 trigram 索引入 V2 | ripgrep 结果可定位到行列；.gitignore 语义、文件类型判定、大小写敏感均可配置；V2 索引建成后两路一致性回归再启用 |
**4.3.1 首期语言支持矩阵（OQ-9）**

| 语言 | 优先级/批次 | 语法高亮 | 语言服务器 | 调试适配器 |
| --- | --- | --- | --- | --- |
| Rust | **第一批（优先）** | tree-sitter | rust-analyzer | lldb-dap |
| Go | **第一批（优先）** | tree-sitter | gopls | dlv（DAP 模式） |
| TypeScript / JavaScript | 第二批跟进 | tree-sitter | tsserver / vtsls | node --inspect |
| Python | 第二批跟进 | tree-sitter | pylsp / pyright | debugpy |

语言服务器与调试适配器均由 Server 侧托管与监管；新增语言以插件形式扩展，不修改内核。v0.23 批次互换（Rust/Go 先于 TS/Python）：理由为 Harnix 自身 dogfood 开发栈即 Rust（M2.5 立即可用 RA），且 Go 远程开发属 P0 用户群；代价须明示——rust-analyzer 的 build script/过程宏执行面随第一批提前进入（纳入 D65 执行面枚举与 M-1 第 5 轨），TS/Python 的 LSP/DAP 相应递延至 M3。
