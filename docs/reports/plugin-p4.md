# 插件系统 P4 验收报告（L3 双协议独立进程监管与第一方 SVN 插件）

日期：2026-12-29  
范围：`harnix-plugin::l3`、`harnixd::plugins::process`、`harnixd::plugins::svn`、独立二进制 `harnix-svn-plugin`

## 已实现内容

1. **L3 双协议纯数据编解码**（[l3.rs](file:///Users/xdo/ws/harnix/crates/harnix-plugin/src/l3.rs)）：
   - 支持显式选择的 3 种传输分帧模式：`protobuf-v1`（4 字节大端长度前缀 + prost）、`jsonrpc-2.0:content-length`（`Content-Length` 头）、`jsonrpc-2.0:ndjson`（按行分隔 JSON）。
   - 严格按清单选择解析，**绝不靠内容猜测切换格式**；支持单条消息大小上限检查（默认 4 MiB）与格式错配立刻拒绝。
   - 两种协议共享统一语义：`HandshakeReq`/`HandshakeResp`、`Request`/`Response`、`Cancel`、`Chunk`（JSON-RPC 内以 hex 编码二进制分块）、`HealthPing`/`HealthPong`。

2. **L3 进程监管、退避熔断与脱敏日志**（[process.rs](file:///Users/xdo/ws/harnix/crates/harnixd/src/plugins/process.rs)）：
   - `L3ProcessClient` 支持通过 `PluginSandbox::spawn_stdio` 在插件专用沙箱中启动独立子进程，完成显式协议握手并记录冷启动耗时。
   - 支持 15 秒健康探活（`health_ping`）、分块响应重组、在途取消指令下发（`L3Cancel`）以及优雅/强制回收（`shutdown` + `Drop`）。
   - `CrashSupervisorState` 实现 60 秒滑动窗口统计、1s / 3s / 10s 退避和连续 3 次崩溃触发熔断；重启分配全新 `instance_id` 并递增 `generation`。
   - `RedactedLogRing` 对 stderr 行做凭据脱敏（`Bearer` / `Authorization` / `password=` / `token=` / `api_key=` / `--password` -> `[REDACTED]`），严格截断为最新 4 KiB。
   - **禁止自动重放有副作用请求**：`side_effectful = true` 的请求遇到进程崩溃、EOF 或超时时明确返回 `RESULT_UNKNOWN`。

3. **第一方 SVN 插件与独立进程二进制**（[svn.rs](file:///Users/xdo/ws/harnix/crates/harnixd/src/plugins/svn.rs)、[harnix-svn-plugin.rs](file:///Users/xdo/ws/harnix/crates/harnixd/src/bin/harnix-svn-plugin.rs)）：
   - `SvnBackend` trait 隔离系统 CLI；`SystemSvnBackend` 只探测系统 `svn` 或用户自定义路径，缺失时返回含 macOS / Ubuntu / Windows 安装命令的分平台引导，**不内置预编译二进制**。
   - 严格 `--xml` 状态机解析 `status`、`info`、`log`、`ls`、`diff --summarize`（含 XML 实体解码）；解析失败直接报错 `SVN_XML_PARSE`，绝不猜测本地化自然语言提示。
   - 完整 Unified Diff 解析（`parse_unified_diff`）保留文件路径、增删行、上下行号、二进制文件标记（`is_binary`）与属性变更（`property_changes`，按路径精准回挂不打乱文件顺序）。
   - `SvnService` 覆盖全部 13 条 FR-D6 首版命令：只读（`status`/`info`/`log`/`ls`/`diff_summarize`/`diff`）与写操作（`checkout`/`update`/`commit`/`revert`/`resolve`/`add`/`delete`/`move`，路径前加 `--` 防参数注入，退出码为 0 后自动回查 `status`，断连/超时返回 `RESULT_UNKNOWN` 不自动重试）。
   - 首版范围外命令 `merge` 与 `externals` 明确返回 `SVN_UNSUPPORTED`。
   - `harnix-svn-plugin` 为可独立执行的 2.8 MiB 二进制，支持 `--protocol`、`--mock`、`--svn-bin`，大 diff 自动按分块 `L3Chunk` 流式返回。

## 验证结果

全部于 2026-12-29 在本机（macOS x86_64，Rust 1.100.1，全离线缓存）实跑：

- `cargo test --offline -p harnix-plugin --test l3_protocol`：2/2 通过（三种模式全消息往返、超限与格式错配拒绝）。
- `cargo test --offline -p harnixd --test plugin_p4_l3_svn -- --nocapture --test-threads=1`：4/4 通过：
  - 三种协议共享同一套握手、探活、分块 diff、commit 核对、错误返回、在途取消、有副作用崩溃防重放（`RESULT_UNKNOWN`）、stderr 脱敏与重启换新实例套件。
  - 冷启动 + 握手实测（跳过系统重编首次扫描缓存后）：`ProtobufV1` **480.74ms**（首次扫描）、`JsonRpc20ContentLength` **7.14ms**、`JsonRpc20Ndjson` **5.20ms**（全部 `< 500ms`；说明：刚重新编译 Mach-O 二进制后的第一次 `execve` 会触发 macOS 安全扫描约 720–840ms，缓存后均在 5–8ms）。
  - macOS Seatbelt 沙箱实测：真实独立 `harnix-svn-plugin` 在无网络、无 fork、禁读工作区策略下成功握手、探活并执行 `svn.status`。
  - 退避/熔断状态机与 4 KiB 脱敏日志环形缓冲验证通过。
  - 13 条 FR-D6 SVN 命令（模拟后端）、二进制与属性变更 diff、损坏 XML 拒绝、断连 `OutcomeUnknown`、`merge`/`externals` 拒绝、缺失 `svn` 分平台引导全部通过。
- `cargo fmt --all -- --check`：通过。
- `cargo clippy --offline --workspace --all-targets -- -D warnings`：零警告通过。
- **全工作区全特性测试**：`cargo test --offline --workspace --all-features --no-fail-fast -- --test-threads=2`：**641 项通过，0 项失败，1 项默认忽略**（`bench_20050_files_cold_refresh_and_first_search`）。

## 本机未实测项

- 本机未安装系统 `svn` CLI，未在真实 `svn://`、`svn+ssh://`、`http(s)://` 或 `file://` SVN 仓库上实测（均通过 `MockSvnBackend` 与 `--mock` 独立进程验证）。
- Linux `bwrap` 与 Windows `AppContainer` 沙箱下的 L3 独立进程运行（本机仅实测 macOS Seatbelt）。
- 桌面端 SVN 面板 UI 的人工点击验收。
