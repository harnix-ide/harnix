# M3 远程化验收报告

日期：2026-12-15  
结论：**M3 出口标准全部达标，接下来按序推进 M4a（单 Agent 顾问模式首发线）。**

## 1. M3 核心交付物

1. **协议扩展、双向流复用与防队头阻塞（`crates/harnix-protocol`）**
   - `messages.rs` 新增 `StreamKind::PortForward`、`StreamPriority` 三级优先级及 `StreamHeader.resolved_priority()`，新增工作区浏览/读写（`FsList*`/`FsRead*`/`FsWrite*`）、断线事件游标补拉（`EventPoll*`）、双向端口转发（`PortForward*`）和分片校验传输（`FileTransfer*`）protobuf 消息，挂入 `ControlEnvelope` tag 40–49。
   - `mux.rs` 新增 `PriorityGate` 发送让路门控、`MuxClient::connect_with_inbound` 与 `serve_connection_duplex` / `MuxServerHandle` 双向开流能力。
2. **远程引导、统一传输流、双向转发与第二批 LSP（`crates/harnixd`）**
   - `main.rs` / `lib.rs` 新增 `--ensure-daemon` 独占锁引导与常驻拉起，输出单行引导 JSON 供系统 SSH 获取远端 `0600` UDS 路径与令牌。
   - `transfer.rs` 实现路径越界防护（拒绝绝对路径、`..` 与逃逸软链）、`FsWrite` 乐观并发冲突检测与原子覆盖、`StreamKind::FileTransfer` 64 KiB 分片上传/下载、断点续传、取消清理 `.part` 与整文件 SHA-256 校验（失败不留半截目标文件）。
   - `forward.rs` 在同一条 `yamux` 连接上承载 `local` 正向转发与 `remote` 服务端反向开流转发，并用连接句柄列表保证多连接/临时探活退出时不误断主连接。
   - `events.rs` 维护有界环形事件日志（最多 512 条），供重连按 `since_seq` 补拉增量事件。
   - `lsp.rs` 扩展第二批语言（TS/JS、Python），保持按 `(workspace_root, language)` 隔离进程并沿用 D65 信任门控与敏感环境变量清洗。
3. **系统 SSH 单隧道、断线重连、纯 SFTP 工具模式与远程 UI（`crates/harnix-desktop`、`crates/harnix-workspace`）**
   - `remote.rs` 封装系统 `ssh` 单隧道（强制 `StrictHostKeyChecking=yes`、`BatchMode=yes`、`ExitOnForwardFailure=yes`、`ControlMaster=no`），按 4 个阶段输出可读诊断并硬拒绝主机密钥变更。
   - `sftp.rs` 提供纯 SSH SFTP 工具模式（列目录、先写 `.harnix-sftp-part` 再原子 `rename` 上传/下载、带排除规则的批量上传）。
   - `client.rs` 增加 `start_remote`、5 秒心跳探测、隧道异常断开自动重连（按游标补拉事件并自动重附着活跃 PTY）与入站反向端口转发桥接。
   - `launch.rs` 新增 `--ssh`、`--ssh-config`、`--remote-runtime-dir`、`--remote-server-bin`、`--sftp-only`；`ui.rs` 新增 **SSH** 与 **传输** 抽屉标签页并复用底部状态栏展示连接状态。

## 2. 实测验证结果

### 2.1 跨系统真机实测（macOS 客户端 → Lima Ubuntu 26.04.1 `linux/x86_64` 服务端）

使用真实 VM `/etc/ssh/ssh_host_ed25519_key.pub` 组装严格 `known_hosts`（开启 `StrictHostKeyChecking yes` 与 `NoHostAuthenticationForLocalhost no`），由 macOS `target/debug/harnix --check-connect` 直连 Linux 版 `/tmp/hx-vm-target/release/harnixd`：

| 场景 | 实测建连耗时 (`connect_ms`) | 首帧 Ping RTT (`rtt_ms`) | 结论 |
| --- | --- | --- | --- |
| 第 1 次（冷启 `--ensure-daemon`） | `1619.66 ms` | `0.86 ms` | 低于 NFR-P4 `< 2000 ms` |
| 第 2 次（复用远端常驻 `harnixd`） | `540.95 ms` | `0.64 ms` | 低于 NFR-P4 `< 2000 ms` |
| 第 3 次（复用远端常驻 `harnixd`） | `525.65 ms` | `1.02 ms` | 低于 NFR-P4 `< 2000 ms` |
| `ProxyJump` 双跳（经 `lima-vm` 跳连 `127.0.0.1:22`） | `1113.34 ms` | `0.81 ms` | 低于 NFR-P4 `< 2000 ms` |

### 2.2 全工作区测试与 OpenSSH 全链路端到端验证

最后一次代码修改后全量运行：
- `cargo fmt --all -- --check`：退出码 `0`
- `cargo clippy --offline --workspace --all-targets -- -D warnings`：退出码 `0`，零警告
- `cargo test --offline --workspace --all-features -- --nocapture`：**7 个 crate 共 65 项全绿（0 failed / 0 ignored）**：
  - `harnix-core`：6/6；`harnix-theme`：3/3；`harnix-workspace`：7/7；`harnix-editor`：8/8；`harnix-protocol`：12/12；
  - `harnixd`：单元测试 1/1、`daemon_lifecycle` 2/2、`m2_services` 5/5（`NFR_P11` `p95=19.06ms`、`NFR_P6` `p95=1.29ms`）、`m25_dogfood` 3/3、`m3_services` 5/5（4 MiB 传输 + PTY 高压刷屏下控制面 `M3_PRIORITY_CONTROL_UNDER_FLOOD p95_ms=0.48`）；
  - `harnix-desktop`：单元测试 12/12、`m3_remote` OpenSSH 端到端 1/1（`M3_E2E_SSH_CONNECT_MS=1000.32`、`M3_E2E_PROXYJUMP_MS=320.03`、`M3_E2E_RECONNECT_MS=158.18 same_pid=true reused=true`，覆盖 `known_hosts` 篡改硬拒绝、1 MiB 分片传输校验、过滤批量上传、双向 `local`/`remote` 端口转发、隧道强杀断线重连保留 PTY 环境变量及纯 SSH SFTP 工具模式）。

## 3. 已登记的真机补测边界（不阻断 M4a）

- **独立双物理机跳板矩阵**：本轮 `ProxyJump` 已在真实 OpenSSH + Ubuntu Linux VM 双层转发拓扑上实测通过，独立双物理主机拓扑待实际远端机器就绪后补充复测。
- **TS/JS 与 Python 真实二进制 LSP**：当前已在 mock LSP 上跑通 `typescript` / `python` 进程隔离与 D65 门控；宿主机真实 `typescript-language-server` / `pyright-langserver` 二进制待对应环境补充回归。
