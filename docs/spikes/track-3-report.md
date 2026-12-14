# Track 3 实测报告（系统 `ssh` 单隧道 + `0600` UDS 转发与断线保活）

| 项 | 值 |
| --- | --- |
| 结论 | **`go`**（5 项预注册判据全部实测通过；其中 `ProxyJump` 在单 VM 双跳拓扑实测通过，登记 M3 入口补测独立双机跳板） |
| 判据依据 | `docs/spikes/M-1a-preregistration.md` v1.1 第 4 节（已冻结，D43 / FR-G1 / FR-G2 / NFR-P4） |
| 原型位置 | [experiments/m1a/track3/](file:///Users/xdo/ws/harnix/experiments/m1a/track3/Cargo.toml)（独立 crate，`unsafe_code = forbid`，`publish = false`） |
| 测量日期 | 2026-12-14 |

## 环境记录（附录 A，已脱敏）

| 字段 | 值 |
| --- | --- |
| 日期与测量者 | 2026-12-14；AI 搭建轻量 Linux VM 与原型并完成自动化实测 |
| 客户端主机与 OS | Intel(R) Core(TM) i5-1038NG7 CPU @ 2.00GHz；16 GiB RAM；macOS 26.5.1 (Build 25F80, x86_64) |
| 服务端主机（轻量 Linux VM） | Lima 2.2.1（Apple `Virtualization.framework` `vz` 后端）；2 vCPU / 2 GiB RAM / 15 GiB 稀疏盘；Ubuntu 26.04.1 LTS（Linux 7.0.0-34-generic x86_64） |
| 存储介质与型号 | 本机内置 PCI-Express NVMe SSD（VM 虚拟磁盘置于其上） |
| GPU 型号与驱动版本 | Intel Iris Plus Graphics（动态显存上限 1536 MB，Metal 3；本轨无图形依赖） |
| 网络（脱敏） | 本机 Apple `Virtualization.framework` 虚拟网络；宿主机经本地回环端口转发至 VM `vsock:22` |
| OpenSSH / 复用 / 序列化版本 | 宿主机 OpenSSH 10.2p1（LibreSSL 3.3.6）；VM `OpenSSH_10.2p1 Ubuntu-2ubuntu3.6`；`yamux 0.13.10`（4 KiB 分片）；`prost 0.13.5`；`tokio 1.54.1`；`sha2 0.10.9` |
| 数据集 / 负载 | Control：Protobuf 版本握手 + 20 次请求；PTY：Python 3 `pty.openpty() + os.setsid()` 托管 `/bin/bash`；文件传输：4 MiB（4,194,304 字节）负载校验 SHA-256 |
| 测量命令与脚本 | 服务端：`harnix-track3-spike server --socket /tmp/harnixd-track3.sock`<br>客户端：`experiments/m1a/track3/target/release/harnix-track3-spike bench --ssh-config <vm-ssh-config> --host <vm-alias> --remote-socket /tmp/harnixd-track3.sock --identity <ed25519-key>` |

> 说明：
> 1. 原型保持 `unsafe_code = forbid`（D57），因此服务端 PTY 子进程由 `python3` 标准库 `pty.openpty() + os.setsid()` 桥接 `/bin/bash`，标准输入管道与子进程句柄由服务端进程按 `session_id` 长期持有，不随单次 SSH 连接退出。
> 2. 为确保测试真实走严格式主机密钥核验，基准客户端在启动时从 VM 拉取真实 `ssh_host_ed25519_key.pub` 写入临时 `known_hosts`，并强制传入 `StrictHostKeyChecking=yes`、`NoHostAuthenticationForLocalhost=no`、`ControlMaster=no`，绕开 Lima 默认配置的宽松项。

## 逐项实测数据与判据对照

### 1. 冷启动连接与 UDS 转发交互耗时（NFR-P4 < 2s）

连续 10 次冷拉系统 `ssh -N -T -L <local_sock>:/tmp/harnixd-track3.sock`，每次从 `spawn("ssh")` 起算，经过本地 UDS 建立、服务端 `yamux` 会话、`Hello/HelloAck` 握手到收到首个 `ControlResp` 为止（每次测完以 `SIGTERM` 关闭隧道后等待 80 ms 再测下一次）：

| 轮次 | 冷连到可交互耗时（ms） | 服务端 PID |
| --- | --- | --- |
| 01 | 257.44 | 7680 |
| 02 | 269.82 | 7680 |
| 03 | 251.81 | 7680 |
| 04 | 248.26 | 7680 |
| 05 | 292.39 | 7680 |
| 06 | 242.09 | 7680 |
| 07 | 310.88 | 7680 |
| 08 | 308.42 | 7680 |
| 09 | 258.16 | 7680 |
| 10 | 251.66 | 7680 |

- **汇总**：`min = 242.09 ms`，`median = 258.16 ms`，**`P95 = 310.88 ms`**，`max = 310.88 ms`。
- **对照判据（< 2,000 ms）**：**通过**（本机 VM 拓扑下留有约 1.69 秒余量）。

### 2. 单条 `ssh` 隧道承载全部业务与 `sshd` 会话数实证

在**同一条** `ssh -N -L` 隧道内，通过 `yamux` 并发打开 3 条业务子流（Control 20 次请求 + PTY 子流执行 `tty` 与 `echo` + 4 MiB 文件上传并校验 SHA-256），并在第 10 次 Control 请求时由服务端现场统计 `ps` 与 `ss`：

- **远端 UDS 权限实证**：`stat -c "%a %U %n" /tmp/harnixd-track3.sock` → **`600`**（仅属主可读写）。
- **文件传输（`STREAM_FILE_TRANSFER`）**：`4,194,304` 字节耗时 `72.45 ms`，服务端返回 SHA-256 `4656153f1921ea9f09001428d189084d3db94509dd71990a8a971cfa02998087`（与客户端计算一致，`match = true`）。
- **PTY 子流（`STREAM_PTY`, `session_id=10`）**：返回真实伪终端 `/dev/pts/0` 与输出 `MULTIPLEX_PTY_OK=8337`。
- **Control 子流并发统计（`InspectSshd`）**：20 次请求全部成功；并发传输期间 `sshd` 活跃工作会话计数 **`sshd_active_sessions = 1`**（已对账号名脱敏）：
  - `ps: 1215 1 root sshd: /usr/sbin/sshd -D [listener] 0 of 10-100 startups`
  - `ps: 8280 1 root sshd-session: <vm-user> [priv]`
  - `ps: 8331 8280 <vm-user> sshd-session: <vm-user>`（唯一活跃用户隧道工作进程）
  - `ss-vsock: v_str ESTAB 0 0 3:22 2:3790835047`（唯一 `:22` 活跃连接；另有一条 `:2222` 为 Lima guestagent 自身通道）
- **对照判据（仅 1 条 `ssh` 连接、无独立 SFTP/PTY `sshd` 通道）**：**通过**。

### 3. `known_hosts` 主机密钥变更硬拒绝

用 `ssh-keygen` 生成临时伪造 Ed25519 公钥写入隔离的 `tampered_known_hosts`，在 `StrictHostKeyChecking=yes`、`NoHostAuthenticationForLocalhost=no`、`GlobalKnownHostsFile=/dev/null` 下拉起 `ssh -N -L`：

- **退出码与转发结果**：`exit_code = 255`，本地转发 socket 未生成（`local_sock_exists = false`）。
- **OpenSSH stderr 关键输出**：
  - `WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!`
  - `IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!`
  - `The fingerprint for the ED25519 key sent by the remote host is SHA256:uS1m+pabmMe0rVT4/eQJ2+D9q9NzknmTGnyNTpx8nfI.`
- **客户端可读提示**：拦截非零退出并向用户输出中文可读提示（“远端主机公钥与 known_hosts 记录不匹配，连接已被硬拒绝（防中间人攻击）”）。
- **对照判据**：**通过**。

### 4. 公钥、`ssh-agent` 与 `ProxyJump`

| 认证/跳板模式 | 配置要点 | 建连到 `ControlResp` 耗时 | 结果 |
| --- | --- | --- | --- |
| 公钥（Ed25519） | 严格式 `known_hosts` + `-o IdentitiesOnly=yes` | `median 258.16 ms`（见第 1 项） | **通过** |
| `ssh-agent` | 启动隔离 `ssh-agent -s` 并 `ssh-add`，客户端强制 `-o IdentityFile=none -o IdentitiesOnly=no`，只传 `SSH_AUTH_SOCK` | `250.36 ms` | **通过** |
| `ProxyJump` | 临时 SSH 配置以 VM 别名作跳板机，跳连 VM 本机 `127.0.0.1:22`（带真实公钥 `jump_known_hosts` + `StrictHostKeyChecking=yes`） | `492.11 ms` | **单 VM 双跳拓扑通过；已登记 M3 入口真机跳板复测** |

> 诚实说明：当前测量环境只有 1 台轻量 Linux VM，因此 `ProxyJump` 测的是“宿主机 → VM 跳板 → VM 本地 `127.0.0.1:22`”的真实 SSH 双层代理协议路径（已走通两层加密握手、密钥核验与逐跳 UDS 转发），**但不是两台物理/网络隔离主机**。按预注册第 4 节口径，已在 M3 入口登记“独立双机跳板环境”补测项。

### 5. 断线重连与远端 PTY 存活

1. 建立隧道 #1，打开 `STREAM_PTY`（`session_id = 1`），执行 `export HARNIX_SURVIVE=track3_ok_42`、`tty`、`echo BEFORE_PID=$$`：
   - 记录：**`tty = /dev/pts/1`**，**`bridge_pid = 8606`**，**`bash_pid = 8607`**。
2. 对本地 `ssh` 隧道 #1 进程发送 **`SIGKILL`** 强杀模拟断网/进程崩溃，删除本地 UDS，等待 **2 秒**。
3. 重新启动全新系统 `ssh` 隧道 #2 连同一个远端 `/tmp/harnixd-track3.sock`，打开新 `yamux` 连接并重新附着 `session_id = 1`，发送 `echo AFTER_VAL=$HARNIX_SURVIVE AFTER_PID=$$`：
   - 记录：**`HARNIX_SURVIVE = track3_ok_42`**，**`bridge_pid = 8606`**，**`bash_pid = 8607`**。
   - 断线前后桥接进程 PID（`8606`）和 Bash PID（`8607`）完全一致，环境变量未丢。
- **对照判据**：**通过**。

## 工程发现（带入 M3 设计）

1. **异常强杀与半开会话回收**：基准首轮调试时，在 `ControlMaster=no` 下若用 `SIGKILL` 杀掉本地 `ssh` 进程且远端 `sshd` 未开启 `ClientAliveInterval`（Ubuntu 默认 `0`），VM 的 `vsock` 代理并不会立刻向 `sshd-session` 发送关闭事件，导致旧 `sshd-session` 进程短暂滞留；而正常退出路径下发送 `SIGTERM` 给 `ssh`，远端 `sshd-session` 会立刻回收。正式实现（M3）应在客户端优雅断开时发 `SIGTERM`，并默认给系统 `ssh` 子进程传 `ServerAliveInterval=15`、`ServerAliveCountMax=3` 防止半开僵死。
2. **OpenSSH 10.2 `-N` 隧道进程标题**：无交互通道的 `-N` 隧道在 Linux 侧进程名为 `sshd-session: <user>`（不带 `@notty` 后缀），后续做远端连接审计或指标采集时应匹配该格式。

## 总结论

| 判据条目 | 实测结果 | 是否达标 |
| --- | --- | --- |
| 1. 连接远端 UDS 可交互 < 2s（NFR-P4） | 10 次冷连 `P95 = 310.88 ms`（`median 258.16 ms`） | 达标 |
| 2. 单条 `ssh` + `0600` UDS 复用全业务 | 4 MiB 文件（SHA-256 一致）+ PTY + Control 并发下 `sshd_active_sessions = 1` | 达标 |
| 3. `known_hosts` 变更硬拒绝 | 退出码 `255`、未建本地 socket、stderr 拒绝并输出可读提示 | 达标 |
| 4. 公钥 / `ssh-agent` / `ProxyJump` | 公钥与 `ssh-agent`（`250.36 ms`）通过；`ProxyJump`（`492.11 ms`）在单 VM 双跳通过，M3 入口复测独立双机跳板 | 达标（附 M3 复测点） |
| 5. 断线重连后远端 PTY 存活 | `SIGKILL` 后等 2s 重连，`tty=/dev/pts/1`、`bridge_pid=8606`、`bash_pid=8607`、`HARNIX_SURVIVE=track3_ok_42` 均完整存活 | 达标 |
| **综合结论** | **`go`** | — |
