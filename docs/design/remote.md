# 远程传输底座（技术）

这里装机制：一条 SSH 连接怎么同时承载终端、文件传输、端口转发和控制面；应用层多路复用和 SSH 通道是一层还是两层；连接保活和重连怎么复用同一个逻辑会话。先说清一个词：多路复用是一条连接上同时跑好几路互不干扰的通信。

## 3.4 SSH 作为传输底座

~~~mermaid
sequenceDiagram
    participant C as Harnix Client
    participant SSH as SSH 单连接
    participant D as harnixd（远端）
    C->>SSH: 建立连接（密钥 / 密码 / agent）
    C->>SSH: 开端口转发通道 → 远端回环 TCP（控制面）
    SSH->>D: 转发到远端回环端口
    C->>SSH: 开 channel 0 → PTY 交互
    SSH->>D: 转发
    C->>SSH: 开 channel 1 → sftp 传输
    SSH->>D: 转发
    C->>SSH: 开 channel 2 → TCP 端口转发
    SSH->>D: 转发
~~~

- 单条 SSH 连接承载终端、SFTP、端口转发、Server 控制面，避免多次握手（对应 D11 的 SSH 建连 <2s）；应用层 stream mux 才是语义层，SSH channel 只作传输映射（见 [3.3](protocol.md)）。
- 已知主机校验（known_hosts）、跳板机（ProxyJump）、SSH agent 转发、密钥管理必须原生支持。
- 连接保活与断线重连：心跳 + 会话保持，重连后复用同一逻辑会话。
**约束**

- D21（v0.2）确认 V1 不支持 FTP，传输能力仅 SFTP / SCP。若后续出现嵌入式固件升级等硬需求，以受限插件形式单独提供，不进入核心默认路径。
- tmux 与 GPU 图形协议属终端内核增强，**入 V2**（OQ-10 v0.19 定案，不再「可裁剪」）：届时 tmux 会话由 Server 侧维护以支持断线保持；GPU 图形协议仅影响终端渲染层，不改远端协议。V1 终端只做 PTY+shell 集成（FR-G3）。
- 远程场景下 Agent 与人类操作共享同一套权限体系与审计流水。
- 编号约定：FR-G12 为历史跳号，不回填（保持既有引用稳定）；本域新增 FR 自 FR-G15 起编号。
