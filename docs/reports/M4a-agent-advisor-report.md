# M4a 单 Agent 顾问模式首发线验收报告

日期：2026-12-15  
结论：**M4a 出口标准全部达标，接下来按序推进 M4b（执行模式与生态跟进）。**

## 1. M4a 核心交付物

1. **全新工作区 crate `crates/harnix-agent`（严格保持 `unsafe_code = "forbid"`、`publish = false`，零新增外部依赖）**
   - `provider.rs`：实现 OpenAI 兼容（覆盖 OpenAI、DeepSeek、Qwen、GLM、Kimi、MiniMax、豆包预设与 Ollama/vLLM/LM Studio 本机端点）和 Anthropic 原生（`/v1/messages`、顶层 `system` 与 `cache_control`、`thinking` 与 `tool_use`/`tool_result`）双类适配器；统一语义中间层、能力协商与显式降级提示、三类错误退避/熔断，以及 D60 数据出境三模式门禁（默认 `local_only` 拦截非 loopback 端点）；基于 `tokio::net::TcpStream` 与 stdin 传参 `curl --config -` 实现 HTTP/HTTPS 与 SSE 流式传输，API Key 不出现在命令行参数或日志中。
   - `sandbox/`：依据 ADR 0002 把 `experiments/m1b/src/` 正式转正为 `policy.rs`、`macos_seatbelt.rs`、`linux_bwrap.rs`、`proxy.rs`（只读 GET/HEAD 包缓存代理，白名单覆盖 `index.crates.io` / `static.crates.io` / `registry.npmjs.org` / `pypi.org` / `files.pythonhosted.org` / `proxy.golang.org`，硬拒绝 `CONNECT` 与 `github.com`，支持按请求 `Connection: close`）和 `snapshot.rs`（外部 `GIT_DIR` 影子树快照，不改写工作区 `.git`）。
   - `permissions.rs`：实现六层命令权限判定（不可逆动作硬拦截 `> deny_rule / 五类黑名单 > 授权画像/显式 ask > allow_rule > sandbox_default`）、4 组预设授权画像（`read_only_explore`、`build_network`、`test_scratch`、`credential_op`）、单任务授权预算上限（默认 5 次）、人类执行触发器识别（`.git/hooks/`、`.git/config`、`.gitattributes`、`.cargo/config.toml`、`.cargo/config`、`build.rs`、`package.json`、`Makefile`、`.envrc`、`.github/workflows/`）与绑定动作摘要的 HMAC-SHA256 审批令牌（强制要求 `is_trusted_input == true`）。
   - `crypto.rs` & `audit.rs`：纯安全 Rust 实现 SHA-256、HMAC-SHA256 与静态认证加密（随机 16 字节 nonce + SHA-256-CTR + Encrypt-then-MAC）；写入前脱敏（替换为 `[REDACTED:hmac=<12hex>]`，零明文密钥落盘）；维护单调递增 `seq` + SHA-256 哈希链，并将签名链头检查点存放在独立目录，同时检出中间条目篡改与尾部截断；JSONL 导出强制二次确认并附导出者与时间戳水印头。
   - `roles.rs`、`instructions.rs` & `runtime.rs`：5 类预设角色（`designer`、`implementer`、`diagnoser`、`fixer`、`reviewer`）与 `.harnix/agents/*.md` 加载；D26 四层模型覆盖链与 `reviewer`/`implementer` 同模型提醒；从工作区根目录到活动文件目录分级加载 `AGENTS.md` 与附加文件名（含输入消毒、防符号链接越界、零隐式授权）；顾问模式运行时生成待审 Diff 队列（脏缓冲区保护、审批后外部快照+原子落盘、支持一键回滚）与完整任务溯源持久化。
2. **配置与协议扩展（`crates/harnix-workspace`、`crates/harnix-protocol`）**
   - `crates/harnix-workspace/src/config.rs` 新增 `AgentConfig` 配置段、JSON Schema 校验与越界默认值兜底；`i18n.rs` / `commands.rs` 新增 `agent.toggle_view`、`agent.new_task`、`agent.review_drawer`、`agent.audit_verify` 四条双语命令。
   - `crates/harnix-protocol/src/messages.rs` 保持既有 tag `10..=49` 不变，新增 `ControlEnvelope` tag `50..=67`（`AgentRun*`、`AgentCancel*`、`AgentPatchDecision*`、`AgentGrantDecision*`、`AgentStatus*`、`AgentAuditVerify*`、`AgentAuditExport*`、`AgentProvenance*`、`AgentRollback*`）并启用 `StreamKind::AgentEvents = 4` 流帧（`AgentEventsSubReq`、`AgentStreamEvent`）。
3. **无头服务端托管与桌面工作台接入（`crates/harnixd`、`crates/harnix-desktop`）**
   - `crates/harnixd/src/agent.rs` 与 `lib.rs` 实现按工作区隔离的 `AgentManager`、独立检查点目录（`<runtime_dir>/agent-checkpoints/`）和单拥有者 `tokio::select!` 实时事件流推送。
   - `crates/harnix-desktop/src/client.rs` 与 `ui.rs` 新增 Agent 顾问主视角工作台（角色/出境模式/端点内嵌控制栏、实时流式时间线）、右侧「审批」抽屉（人类执行触发器高危警示边框、真人点击审批 `is_trusted_input: true` + 脏标签保护、外部快照回滚、审计链校验/水印导出与任务溯源列表），保留编辑器标签页与轻量单文件模式。

## 2. 实测验证结果

最后一次代码修改后在 macOS 宿主跑通全套 CI 校验与集成测试：
- `cargo fmt --all -- --check`：退出码 `0`
- `cargo clippy --offline --workspace --all-targets -- -D warnings`：退出码 `0`，零警告
- `cargo test --offline --workspace --all-features -- --nocapture`：**8 个 crate 共 79 项测试全部通过（0 failed / 0 ignored）**：
  - `harnix-agent` 单元测试：`9/9`（crypto HMAC/静态加密、双 Adapter 流式复用一致性、D60 出境与能力降级、四层模型绑定、分级 `AGENTS.md` 与软链拦截、六层命令权限、HMAC 令牌、审计脱敏/加密/篡改与截断检测）
  - `harnix-core`：`6/6`；`harnix-theme`：`3/3`；`harnix-workspace`：`7/7`；`harnix-editor`：`8/8`；`harnix-protocol`：`12/12`
  - `harnix-desktop`：单元测试 `12/12`（含更新后覆写 M4a Agent 主视角与审批抽屉的 `headless_runtime_renders_editor_palette_markdown_and_ime`）+ `m3_remote` OpenSSH 端到端 `1/1`
  - `harnixd`：单元测试 `1/1`、`daemon_lifecycle` `2/2`、`m25_dogfood` `3/3`、`m2_services` `5/5`、`m3_services` `5/5`
  - **`harnixd/tests/m4a_agent.rs`（`5/5`，耗时 8.76s）**：
    1. `m4a_gate1_dual_provider_streaming_events_and_egress`：OpenAI 兼容与 Anthropic 原生 SSE 联调（含 429 重试、推理块、工具调用、`StreamKind::AgentEvents` 实时推送与 D60 `local_only` 阻断外发）；
    2. `m4a_gate2_advisor_sandbox_cargo_test_proxy_and_out_of_bounds_blocks`：macOS Seatbelt 沙箱内跑通真实 `cargo test --offline`（`1 passed`）、真实内核拒绝读 `~/.ssh`、阻断 `python3` 外网连接、Layer 2 黑名单拦截与 Layer 1 `rm -rf /` 硬拦截，以及 `PackageCacheProxy` 白名单命中和 `403 Forbidden` 拦截 `github.com` / `CONNECT`；
    3. `m4a_gate3_trigger_highlight_hmac_approval_dirty_guard_and_rollback`：顾问模式不直接改盘、`.cargo/config.toml` 人类执行触发器告警、伪造/非可信来源审批拒绝、脏缓冲区拦截不消耗原令牌、合法审批生成外部 `GIT_DIR` 快照（工作区无 `.git` 污染）并原子落盘，随后 `AgentRollbackReq` 精确恢复；
    4. `m4a_gate4_audit_secret_redaction_tamper_truncation_and_export`：确认磁盘与导出均零明文 `sk-test-secret-1234567890abcdef`、密文保护生效、拒绝未二次确认导出、带水印头导出、准确检出尾部截断与中间行篡改；
    5. `m4a_gate5_hierarchical_instructions_d26_and_provenance`：验证分层 `AGENTS.md`/`CLAUDE.md` 注入、`.harnix/agents/reviewer.md` 自定义角色、D26 `role_config` 模型覆盖、`reviewer/implementer` 同模型提醒与任务溯源回放。

## 3. 已知边界与跨平台补测说明

- **Linux `bwrap` 与 Windows 原生沙箱**：本轮全量 79 项测试与真实沙箱验证在 macOS Seatbelt 宿主跑通；Lima Ubuntu VM（`harnix-test`）因 VM 本地缺少 `rune` 的 git 离线依赖缓存，未在本轮 VM 内重新构建测试（`linux_bwrap.rs` 复用自已通过 M-1b 实测的原型）；Windows 当前维持 ADR 0002 第一档默认 fail-closed，推荐运行在 WSL2 内 `harnixd`。
- **真实云端商业 LLM 端点**：本轮在本地 TCP HTTP/SSE mock 服务端上完成 OpenAI 兼容与 Anthropic 原生双类适配器全协议一致性验证；HTTPS 远端走 `curl --config -`（通过 stdin 传入认证头避免命令行泄露），真实商业 API 密钥的线上连通性由用户在开启 `client_proxy` / `cloud_direct` 后按需使用。
