# 远程传输底座（技术）

这里装机制：一条 SSH 连接怎么同时承载终端、文件传输、端口转发和控制面；应用层多路复用和 SSH 通道是一层还是两层；连接保活和重连怎么复用同一个逻辑会话。先说清一个词：多路复用是一条连接上同时跑好几路互不干扰的通信。

## 3.4 SSH 作为传输隧道（v0.37 统合单层化）

~~~mermaid
sequenceDiagram
    participant C as Harnix Client
    participant SSH as 系统 ssh 单隧道
    participant D as harnixd（远端）
    C->>SSH: 建连（~/.ssh/config / ProxyJump / 硬件密钥 / known_hosts）
    SSH->>D: 单条 streamlocal 转发 → 远端 harnixd UDS（或回环端口）
    Note over C,D: 隧道之上全部走 harnixd 应用层 yamux + protobuf（按流优先级调度）
    C->>D: yamux 子流 A（高优）：控制面 / 编辑 delta / 审批
    C->>D: yamux 子流 B（中优）：LSP 查询 / 端口转发管理
    C->>D: yamux 子流 C（低优）：harnixd 托管的 PTY 输出流
    C->>D: yamux 子流 D（低优）：harnixd 统一文件传输流（分片/续传）
~~~

- **单层化原则**：SSH 只做加密与跳板机隧道，**不再**在 `sshd` 上另开 PTY（channel 0）或 SFTP（channel 1）两套通道。所有业务流统一由远端 `harnixd` 通过 `yamux` 多路复用承载（D43 v0.37）。
- **断线不杀终端、操作进审计**：因为 PTY 进程和文件读写都由远端 `harnixd` 托管，SSH 断线只断隧道，远端终端进程天然存活（V1 不用等 tmux 就支持断线保持），文件传输天然经过工作区权限与审计流水。
- **V1 隧道实现**：优先调用系统 `ssh` 子进程建隧道，直接继承 `~/.ssh/config`、ProxyJump、ProxyCommand、FIDO2 硬件密钥和 `known_hosts` 强校验；`russh` 降为后续可选/V2 替换项，不再阻塞 M3 主线。对未部署 `harnixd` 的纯 SSH 主机，保留独立 SFTP 工具模式（明示为非工作区模式）。
- **断开与重连**。用户主动断开后，客户端等用户再次点“连接”。心跳超时或隧道意外中断时，客户端自动重建系统 `ssh` 隧道，重读远端运行信息文件，通过新的 `yamux` 连接向常驻 `harnixd` 按游标补拉增量事件。终端按游标恢复已产生的输出，输入框里的草稿由用户决定何时发送。
- **界面与会话**。终端标签和分屏复用当前工作区的隧道。切换主机或工作区后，界面展示对应的终端和传输队列。手动断开、意外掉线和只读旁观的显示规则见[SSH 面板](ui-architecture.md#ssh-panel)。

**约束**

- D21（v0.2）确认 V1 不支持 FTP，传输能力仅 SFTP / SCP。若后续出现嵌入式固件升级等硬需求，以受限插件形式单独提供，不进入核心默认路径。
- tmux 与 GPU 图形协议属终端内核增强，**入 V2**（OQ-10 v0.19 定案，不再「可裁剪」）：届时 tmux 会话由 Server 侧维护以支持断线保持；GPU 图形协议仅影响终端渲染层，不改远端协议。V1 终端只做 PTY+shell 集成（FR-G3）。
- 远程场景下 Agent 与人类操作共享同一套权限体系与审计流水。
- 编号约定：FR-G12 为历史跳号，不回填（保持既有引用稳定）；本域新增 FR 自 FR-G15 起编号。
