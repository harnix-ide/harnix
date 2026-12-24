# 阶段 1：运行时内核去上限

> **目标**：让 `harnix-agent` 主循环和三个子代理循环不再按步数、Token、调用次数设上限，角色模板不再解析 `max_steps`，无头入口去掉 `--max-steps`。
> **完成后你能**：任务跑过 24 步、累计 60 万 Token、调用 42 次模型都不被截断；子代理跑 9 步仍能拿到最终摘要；角色模板里写 `max_steps: 24` 被安静忽略；`harnixd --max-steps` 报未知参数。
> **对应计划任务**：Task 1–6
> **预计工作量**：2–3 小时，约 -120 行 / 7 个文件

## 1. 这一步在系统里的位置

`harnix-agent` 的 `AgentRuntime` 是所有 Agent 任务的执行内核：它按步骤调模型、执行工具、写审计和事件。桌面端和 `harnixd` 只是把请求递进来、把事件显示出去。

```text
harnixd / 桌面端
   │  SessionTurnRequest / AgentRunRequest / AgentRuntimeConfig
   ▼
AgentRuntime::run_turn_core  ──循环──▶ ResilientProvider::complete (模型调用)
   │  step_progress 事件                     ▲
   ├─ 子代理 subagent_explore / review / worktree   │ 各自的小循环
   └─ 任务完成 / 失败 / 取消 / 暂停         │
```

这一阶段只动内核和它的直接调用方（`harnixd` 的映射代码、两份集成测试）。配置结构、协议字段、桌面设置项和文档留到后续阶段。

## 2. 为什么这么做

- **循环用 `for step in 0u32..` 而不是手工计数的 `loop`**：现有代码有十几个 `continue`，手工计数会被跳过；`step + 1` 表示“第几步”的语义也能原样保留。`0u32..` 是无限迭代器，编译器不会给循环后的 `Ok(())` 报 unreachable 警告（已用 `rustc -D warnings` 验证过）。
- **循环后只留 `Ok(())`**：主循环的所有出口都是 `return`，原来循环后的 `max_steps_reached` 整段是死代码，删掉后留 `Ok(())` 只为满足返回类型。
- **先删运行时限制、后删配置和协议**：Rust 结构体删字段必须同一批改完所有构造点，所以本阶段先在核心结构里保留 `SessionTurnRequest.max_steps`、`AgentRuntimeConfig.task_max_steps` 等字段的“壳”，只把它们的实际作用拿掉；阶段 3 再把壳一次删干净。
- **测试放在同一阶段**：两条新测试分别模拟“累计 60 万 Token 后还要再调一次模型”和“连续 41 次工具调用后再收尾”，修复前会分别撞上 `TASK_TOKEN_BUDGET_EXCEEDED` 和 `TASK_CALL_LIMIT_EXCEEDED`，修复后必须完成。

## 3. 动手前检查

在仓库根目录 `F:\ws\harnix` 执行：

```powershell
git rev-parse --short HEAD
git status --porcelain
rustc --version
cargo --version
```

预期：

- `HEAD` 以 `766c720` 开头；
- `git status --porcelain` 只有未跟踪的 `.agents/`、`.oil-ui/`、`docs/superpowers/`、`skills-lock.json`，没有 `M` 开头的已修改文件；
- 版本是 `rustc 1.100.1` 与对应的 cargo。

## 4. 实现

下面按计划 Task 1–6 的顺序来。每个片段都给了目标文件，替换前先在当前文件里搜片段第一行确认位置；`runtime.rs` 很长，一路用编辑器搜索定位，不要从文件头翻。

### 4.1 角色模板与 `RoleProfile` 去掉 `max_steps`（Task 1）

先改测试，让它变红：在 `roles.rs` 里把测试 `frontmatter_fallbacks_max_steps_and_capability_warnings` 整体替换成下面这个（改名、删掉 `fm.max_steps` 断言、加“旧模板加载后序列化不含 max_steps”的断言）。

<!-- file: crates/harnix-agent/src/roles.rs -->
<!-- region: tests::frontmatter_fallbacks_and_capability_warnings -->

```rust
    #[test]
    fn frontmatter_fallbacks_and_capability_warnings() {
        let raw = "---\ntitle: 审计员 (auditor)\ndescription: 安全审计\nmodel: anthropic::claude-sonnet-4-20250514\nfallbacks: [openai::gpt-4.1, deepseek::deepseek-chat]\nmax_steps: 24\n---\n只读审查安全边界。";
        let (fm, body) = parse_role_markdown(raw);
        assert_eq!(fm.title.as_deref(), Some("审计员 (auditor)"));
        assert_eq!(
            fm.model.as_deref(),
            Some("anthropic::claude-sonnet-4-20250514")
        );
        assert_eq!(
            fm.fallbacks,
            vec![
                "openai::gpt-4.1".to_string(),
                "deepseek::deepseek-chat".to_string()
            ]
        );
        assert_eq!(body, "只读审查安全边界。");

        // 旧模板里残留的 max_steps 不再解析，也不出现在序列化后的角色定义里
        let tmp = std::env::temp_dir().join(format!("harnix-role-fm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let agents_dir = tmp.join(".harnix").join("agents");
        fs::create_dir_all(&agents_dir).unwrap();
        fs::write(agents_dir.join("auditor.md"), raw).unwrap();
        let loaded = load_roles(&tmp);
        let auditor = loaded.iter().find(|r| r.name == "auditor").unwrap();
        let serialized = serde_json::to_string(auditor).unwrap();
        assert!(!serialized.contains("max_steps"), "{serialized}");
        let _ = fs::remove_dir_all(&tmp);

        let caps = ProviderCapabilities {
            supports_tools: false,
            context_window: 8192,
            ..ProviderCapabilities::default()
        };
        assert_eq!(check_role_model_capabilities("implementer", &caps).len(), 1);
        assert_eq!(check_role_model_capabilities("reviewer", &caps).len(), 1);
        assert!(
            check_role_model_capabilities("reviewer", &ProviderCapabilities::default()).is_empty()
        );
    }
```

这时跑 `cargo test -p harnix-agent roles::` 会失败（序列化结果里还有 `"max_steps":null`）。接下来改实现。

1）`RoleProfile` 结构删掉 `max_steps` 字段：

<!-- file: crates/harnix-agent/src/roles.rs -->
<!-- region: struct RoleProfile -->

```rust
/// 单个 Agent 角色定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleProfile {
    pub name: String,
    pub title: String,
    pub description: String,
    pub system_prompt: String,
    pub default_model: Option<String>,
    #[serde(default)]
    pub fallbacks: Vec<String>,
    pub source: String,
}
```

2）`preset_roles()` 里五个 `RoleProfile { ... }` 块各删掉一行 `max_steps: None,`（其余不动）。

3）`load_roles` 里自定义角色的构造删掉 `max_steps: fm.max_steps,`：

<!-- file: crates/harnix-agent/src/roles.rs -->
<!-- region: load_roles 中自定义角色构造 -->

```rust
            map.insert(
                name.clone(),
                RoleProfile {
                    name,
                    title,
                    description,
                    system_prompt: prompt,
                    default_model: fm.model,
                    fallbacks: fm.fallbacks,
                    source: path.display().to_string(),
                },
            );
```

4）`ParsedRoleFrontmatter` 删掉 `max_steps` 字段，`parse_role_markdown` 删掉 `"max_steps" => {...}` 分支（落到 `_ => {}`，旧模板里的这行被安静忽略）：

<!-- file: crates/harnix-agent/src/roles.rs -->
<!-- region: ParsedRoleFrontmatter 与 parse_role_markdown -->

```rust
#[derive(Default)]
struct ParsedRoleFrontmatter {
    title: Option<String>,
    description: Option<String>,
    model: Option<String>,
    fallbacks: Vec<String>,
}

fn parse_role_markdown(raw: &str) -> (ParsedRoleFrontmatter, &str) {
    let trimmed = raw.trim_start_matches('\u{feff}');
    if let Some(after_start) = trimmed.strip_prefix("---\n")
        && let Some(end_idx) = after_start.find("\n---")
    {
        let fm = &after_start[..end_idx];
        let body = after_start[end_idx + 4..].trim_start_matches(['\r', '\n']);
        let mut parsed = ParsedRoleFrontmatter::default();
        for line in fm.lines() {
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
                if val.is_empty() {
                    continue;
                }
                match key.as_str() {
                    "title" => parsed.title = Some(val),
                    "description" => parsed.description = Some(val),
                    "model" | "default_model" => parsed.model = Some(val),
                    "fallbacks" => {
                        let inner = val.trim().trim_start_matches('[').trim_end_matches(']');
                        for item in inner.split(',') {
                            let cleaned = item
                                .trim()
                                .trim_matches('"')
                                .trim_matches('\'')
                                .trim()
                                .to_string();
                            if !cleaned.is_empty() {
                                parsed.fallbacks.push(cleaned);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        return (parsed, body);
    }
    (ParsedRoleFrontmatter::default(), trimmed)
}
```

5）`runtime.rs` 里还有两处引用 `prepared.role_profile.max_steps`，先临时改成只读请求和默认值（Task 3 会整行删掉）。第一处在 `start_session_turn` 里：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: start_session_turn 中 max_steps 计算 -->

```rust
        let rt = Arc::clone(self);
        let dirty_files = req.dirty_files;
        let max_steps = req.max_steps.unwrap_or(cfg.task_max_steps).max(1);
        let enable_proxy = req.enable_package_proxy;
```

第二处在 `run_once` 里：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: run_once 中 max_steps 计算 -->

```rust
        let max_steps = req.max_steps.unwrap_or(cfg.task_max_steps).max(1);
        let res = self
            .run_turn_core(
```

改完跑 `cargo test -p harnix-agent roles::` 应该通过。先别提交，接着做 4.2。

### 4.2 `ResilientProvider` 去掉调用次数与 Token 熔断（Task 2 前半）

`provider.rs` 里 `ProviderConfig` 的两个上限字段和 `ResilientProvider` 的两段检查一起删。

1）`ProviderConfig` 删掉最后两个字段：

<!-- file: crates/harnix-agent/src/provider.rs -->
<!-- region: struct ProviderConfig -->

```rust
/// 运行时服务商连接配置（手写 `Debug` 确保永不打印 `api_key`）。
#[derive(Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub egress_mode: DataEgressMode,
    pub capabilities: ProviderCapabilities,
    pub max_retries: u32,
    pub retry_base_delay_ms: u64,
}
```

2）`ProviderConfig::from_preset_or_default` 末尾的初始化删掉两行：

<!-- file: crates/harnix-agent/src/provider.rs -->
<!-- region: from_preset_or_default 末尾字段初始化 -->

```rust
            egress_mode,
            capabilities,
            max_retries: 3,
            retry_base_delay_ms: 250,
        }
    }
}
```

3）`ResilientProvider` 整个替换：结构体只剩下 `config`，`complete()` 不再累加计数、不再检查上限。重试逻辑（`max_retries`、退避等待）原样保留。

<!-- file: crates/harnix-agent/src/provider.rs -->
<!-- region: struct ResilientProvider 与 impl ResilientProvider -->

```rust
/// 韧性调用包装器：三类错误退避重试。
pub struct ResilientProvider {
    pub config: ProviderConfig,
}

impl ResilientProvider {
    pub fn new(config: ProviderConfig) -> Self {
        Self { config }
    }

    pub async fn complete(
        &mut self,
        req: &ChatRequest,
        stream_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
    ) -> Result<ChatResponse, ProviderError> {
        let adapter = adapter_for_kind(self.config.kind);
        let max_attempts = self.config.max_retries.saturating_add(1).max(1);
        let mut last_err = None;

        for attempt in 0..max_attempts {
            match adapter.complete(&self.config, req, stream_tx.clone()).await {
                Ok(resp) => return Ok(resp),
                Err(ProviderError::Retryable {
                    retry_after_ms,
                    message,
                    status,
                }) => {
                    last_err = Some(ProviderError::Retryable {
                        status,
                        retry_after_ms,
                        message,
                    });
                    if attempt + 1 < max_attempts {
                        let exp = self
                            .config
                            .retry_base_delay_ms
                            .saturating_mul(1u64 << attempt.min(5));
                        let delay_ms = retry_after_ms.unwrap_or(exp).min(15_000);
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                }
                Err(other) => return Err(other),
            }
        }

        Err(last_err.unwrap_or_else(|| ProviderError::Fatal {
            code: "RETRY_EXHAUSTED".to_string(),
            message: "重试次数已用尽".to_string(),
        }))
    }
}
```

### 4.3 `runtime.rs` 清掉预算与熔断的引用（Task 2 后半）

`runtime.rs` 里所有读写 `task_token_budget`、`task_call_limit`、`calls_used`、`tokens_used` 的地方一起删。

1）`prepare_turn_context` 里删掉覆盖预算的一行：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: prepare_turn_context 去掉预算覆盖 -->

```rust
        if find_preset(&model_binding.provider).is_none()
            && model_binding.provider.contains("anthropic")
        {
            provider_cfg.kind = ProviderKind::AnthropicNative;
        }
        model_binding.warnings.extend(check_role_model_capabilities(
```

2）`run_turn_core` 开头的两个告警标志删掉：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: run_turn_core 初始化变量去掉预算标志 -->

```rust
        let mut active_resilient = ResilientProvider::new(prepared.provider_cfg.clone());
        let mut fallback_idx = 0usize;
        let pause_flag = self
```

3）`run_turn_core` 里的回退资格判断：`match` 里只剩 `ContextTooLong` 和 `EGRESS_BLOCKED_LOCAL_ONLY` 两种不允许回退：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: run_turn_core 回退资格判断 -->

```rust
                        let eligible_for_fallback = match &provider_err {
                            ProviderError::ContextTooLong { .. } => false,
                            ProviderError::Fatal { code, .. }
                                if matches!(code.as_str(), "EGRESS_BLOCKED_LOCAL_ONLY") =>
                            {
                                false
                            }
                            _ => true,
                        };
```

4）回退配置创建删掉 `fb_cfg.task_token_budget = ...` 一行：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: run_turn_core 回退配置创建 -->

```rust
                            if find_preset(&fb_provider).is_none()
                                && fb_provider.contains("anthropic")
                            {
                                fb_cfg.kind = ProviderKind::AnthropicNative;
                            }

                            let from_label = current_label;
```

5）回退后重建 `ResilientProvider`，不再继承计数：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: run_turn_core 重建回退提供商 -->

```rust
                            active_resilient = ResilientProvider::new(fb_cfg);
                            continue;
                        }
```

6）删掉 Token 80% 提醒整块，并把第二处 `step_progress` 改成不带总数的文案（这一段把“Token 提醒 + 第二处 step_progress”合并替换）：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: run_turn_core 第二处 step_progress 与 Token 提醒 -->

```rust
            if resp.usage.input_tokens > 0 {
                last_prompt_tokens = resp.usage.input_tokens;
                self.emit_event(
                    task_id,
                    "step_progress",
                    &format!("步骤 {}", step + 1),
                    &json!({
                        "session_id": session_id.unwrap_or(""),
                        "step": step + 1,
                        "active_context_tokens": last_prompt_tokens,
                        "context_window_tokens": context_window_tokens,
                    }),
                );
            }
```

7）三个子代理函数里删掉给 `sub_cfg` 设调用数和 Token 预算的两行，同时把 `let mut sub_cfg` 改成 `let sub_cfg`（后面不再改它，留着 `mut` 会被 clippy 报 `unused_mut`）。

`tool_subagent_review`：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tool_subagent_review 去掉子代理预算 -->

```rust
        let sub_cfg = if let Some(p) = active_provider
            && prepared.model_binding.source_layer == "default"
        {
            p.clone()
        } else {
            prepared.provider_cfg
        };
        let sub_egress = sub_cfg.egress_mode;
        let mut resilient = ResilientProvider::new(sub_cfg);
```

`tool_subagent_worktree`：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tool_subagent_worktree 去掉子代理预算 -->

```rust
        let sub_cfg = match active_provider {
            Some(p) => p.clone(),
            None => {
                let api_key = resolve_provider_api_key(cfg, &prov.model_binding.provider, None);
                ProviderConfig::from_preset_or_default(
                    &prov.model_binding.provider,
                    Some(&prov.model_binding.model),
                    cfg.base_url.as_deref(),
                    api_key,
                    prov.egress_mode,
                )
            }
        };
        let child_provider = sub_cfg.clone();
        let mut resilient = ResilientProvider::new(sub_cfg);
```

`tool_subagent_explore`：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tool_subagent_explore 去掉子代理预算 -->

```rust
        let sub_cfg = match active_provider {
            Some(p) => p.clone(),
            None => {
                let api_key = resolve_provider_api_key(cfg, &prov.model_binding.provider, None);
                let mut pc = ProviderConfig::from_preset_or_default(
                    &prov.model_binding.provider,
                    Some(&prov.model_binding.model),
                    cfg.base_url.as_deref(),
                    api_key,
                    prov.egress_mode,
                );
                if find_preset(&prov.model_binding.provider).is_none()
                    && prov.model_binding.provider.contains("anthropic")
                {
                    pc.kind = ProviderKind::AnthropicNative;
                }
                pc
            }
        };
        let sub_egress = sub_cfg.egress_mode;
```

这一步做完 `cargo check -p harnix-agent` 应能过（此时 `AgentRuntimeConfig` 里那两个字段还在，不影响编译）。

### 4.4 新增两条“超过旧上限也不熔断”的测试（Task 2 测试）

放进 `runtime.rs` 的 `mod tests` 里，紧挨着 `fs_write_step_progress_and_multilang_project_context` 函数后面。两条都用本地 TCP 监听模拟 SSE，不依赖外部网络。此时 `SessionTurnRequest` 还有 `max_steps` 字段，所以测试里先带着 `max_steps: Some(...)`；Task 3 会用批量替换把这几行一起删掉。

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tests（新增 token_usage_over_old_budget_does_not_fuse 与 more_than_40_model_calls_do_not_fuse） -->

```rust
    #[tokio::test]
    async fn token_usage_over_old_budget_does_not_fuse() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let root = temp_test_dir("token-over-budget");
        let _ = fs::remove_dir_all(&root);
        let ws = root.join("ws");
        let state = root.join("state");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("a.txt"), "hello\n").unwrap();
        let rt = AgentRuntime::open(
            ws.clone(),
            state.clone(),
            state.join("ckpt.json"),
            AgentRuntimeConfig::default(),
        )
        .unwrap();

        // 第一步就报 60 万输入 Token（超过旧 50 万预算），第二步正常给终稿
        let tool_body = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices": [{"delta": {"tool_calls": [{
                    "index": 0,
                    "id": "t1",
                    "type": "function",
                    "function": {"name": "fs_list", "arguments": "{\"path\":\".\"}"}
                }]}}],
                "usage": {"prompt_tokens": 600000, "completion_tokens": 5}
            })
        );
        let done_body = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 100, "completion_tokens": 3}
            })
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for body in [tool_body, done_body] {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 64 * 1024];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });

        let (sess_id, task_id) = rt
            .start_session_turn(SessionTurnRequest {
                workspace_root: ws.clone(),
                session_id: None,
                prompt: "超过旧 Token 预算后仍应继续".into(),
                mode: ExecutionMode::Advisor,
                role: "implementer".into(),
                active_file: None,
                provider_override: Some("custom".into()),
                model_override: Some("mock".into()),
                base_url_override: Some(format!("http://{addr}/v1")),
                api_key_override: None,
                egress_mode_override: Some(DataEgressMode::LocalOnly),
                extra_instruction_files: vec![],
                dirty_files: vec![],
                max_steps: Some(6),
                implementer_model: None,
                enable_package_proxy: false,
                proxy_offline_only: true,
                image_paths: Vec::new(),
                inline_images: Vec::new(),
                reasoning_effort_override: None,
            })
            .await
            .unwrap();
        let prov = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(p) = rt.load_provenance(&task_id)
                    && p.status != "running"
                {
                    break p;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("task should finish");
        assert_eq!(prov.status, "completed", "{:?}", prov.error);
        assert!(prov.total_input_tokens >= 600_000);
        assert!(
            rt.load_session(&sess_id)
                .is_ok_and(|s| s.status == "completed")
        );
        rt.shutdown().await;
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn more_than_40_model_calls_do_not_fuse() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let root = temp_test_dir("calls-over-40");
        let _ = fs::remove_dir_all(&root);
        let ws = root.join("ws");
        let state = root.join("state");
        fs::create_dir_all(&ws).unwrap();
        let rt = AgentRuntime::open(
            ws.clone(),
            state.clone(),
            state.join("ckpt.json"),
            AgentRuntimeConfig::default(),
        )
        .unwrap();

        // 前 41 次模型回复都只发一个 task_plan 调用（标题各不相同），第 42 次给终稿
        let mut bodies = Vec::new();
        for i in 1..=41 {
            let args = json!({
                "steps": [{"id": "1", "title": format!("step {i}"), "status": "in_progress"}]
            });
            bodies.push(format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({
                    "choices": [{"delta": {"tool_calls": [{
                        "index": 0,
                        "id": format!("p{i}"),
                        "type": "function",
                        "function": {"name": "task_plan", "arguments": args.to_string()}
                    }]}}]
                })
            ));
        }
        bodies.push(format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"choices": [{"delta": {"content": "finally done"}, "finish_reason": "stop"}]})
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for body in bodies {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 64 * 1024];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });

        let (_sess_id, task_id) = rt
            .start_session_turn(SessionTurnRequest {
                workspace_root: ws.clone(),
                session_id: None,
                prompt: "连续调用 41 次模型后再收尾".into(),
                mode: ExecutionMode::Advisor,
                role: "implementer".into(),
                active_file: None,
                provider_override: Some("custom".into()),
                model_override: Some("mock".into()),
                base_url_override: Some(format!("http://{addr}/v1")),
                api_key_override: None,
                egress_mode_override: Some(DataEgressMode::LocalOnly),
                extra_instruction_files: vec![],
                dirty_files: vec![],
                max_steps: Some(100),
                implementer_model: None,
                enable_package_proxy: false,
                proxy_offline_only: true,
                image_paths: Vec::new(),
                inline_images: Vec::new(),
                reasoning_effort_override: None,
            })
            .await
            .unwrap();
        let prov = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Ok(p) = rt.load_provenance(&task_id)
                    && p.status != "running"
                {
                    break p;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("task should finish");
        assert_eq!(prov.status, "completed", "{:?}", prov.error);
        let assistant_steps = prov
            .messages
            .iter()
            .filter(|m| m.role == ChatRole::Assistant)
            .count();
        assert!(
            assistant_steps >= 42,
            "应至少完成 42 次模型回复，实际={assistant_steps}"
        );
        rt.shutdown().await;
        let _ = fs::remove_dir_all(&root);
    }
```

如果你是在做完 4.2/4.3 之后才加测试，直接跑就会通过；想亲眼看它变红，可以先把 `provider.rs` 的改动 `git stash` 再跑（看它撞 `TASK_TOKEN_BUDGET_EXCEEDED` / `TASK_CALL_LIMIT_EXCEEDED`），然后恢复。这不强制。

### 4.5 主循环改无界，删请求/配置里的 `max_steps`（Task 3）

先改测试再改实现也行：这一步涉及很多必填字段，建议先按下面 1）～10）改 `runtime.rs`，再改 `harnixd`，最后用批量替换清测试字面量。

1）`SessionTurnRequest` 删掉 `pub max_steps: Option<u32>,`：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: struct SessionTurnRequest -->

```rust
/// 异步多轮会话的一轮请求（不阻塞控制通道）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionTurnRequest {
    pub workspace_root: PathBuf,
    pub session_id: Option<String>,
    pub prompt: String,
    pub mode: ExecutionMode,
    pub role: String,
    pub active_file: Option<PathBuf>,
    pub provider_override: Option<String>,
    pub model_override: Option<String>,
    pub base_url_override: Option<String>,
    pub api_key_override: Option<String>,
    pub egress_mode_override: Option<DataEgressMode>,
    pub extra_instruction_files: Vec<String>,
    pub dirty_files: Vec<String>,
    pub implementer_model: Option<String>,
    pub enable_package_proxy: bool,
    pub proxy_offline_only: bool,
    #[serde(default)]
    pub image_paths: Vec<String>,
    #[serde(default)]
    pub inline_images: Vec<InlineImage>,
    #[serde(default)]
    pub reasoning_effort_override: Option<ReasoningEffort>,
}
```

2）`AgentRunRequest` 删掉 `pub max_steps: Option<u32>,`：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: struct AgentRunRequest -->

```rust
/// 启动单次 Agent 任务的请求参数。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRunRequest {
    pub workspace_root: PathBuf,
    pub prompt: String,
    pub role: String,
    pub active_file: Option<PathBuf>,
    pub provider_override: Option<String>,
    pub model_override: Option<String>,
    pub base_url_override: Option<String>,
    pub api_key_override: Option<String>,
    pub egress_mode_override: Option<DataEgressMode>,
    pub extra_instruction_files: Vec<String>,
    /// D26 校验与 FR-F17 同模型提醒用（可选传入最近 implementer 所用 provider/model）。
    pub implementer_model: Option<String>,
    pub enable_package_proxy: bool,
    pub proxy_offline_only: bool,
    #[serde(default)]
    pub image_paths: Vec<String>,
    #[serde(default)]
    pub inline_images: Vec<InlineImage>,
}
```

3）`AgentRuntimeConfig` 的结构字段删掉 `task_max_steps`、`task_token_budget`：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: struct AgentRuntimeConfig 字段 -->

```rust
    pub project_model_override: Option<String>,
    pub extra_instruction_files: Vec<String>,
    pub max_grants_per_task: u32,
    pub ignore_same_model_review_warning: bool,
```

`Default` 实现里也删掉两行：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: AgentRuntimeConfig::default 字段 -->

```rust
            extra_instruction_files: vec!["CLAUDE.md".to_string(), ".cursorrules".to_string()],
            max_grants_per_task: 5,
            ignore_same_model_review_warning: false,
```

4）`ActiveTaskInfo` 删掉 `pub max_steps: u32,`：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: struct ActiveTaskInfo -->

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveTaskInfo {
    pub task_id: String,
    pub session_id: String,
    pub title: String,
    pub mode: String,
    pub role: String,
    pub status: String,
    pub current_step: u32,
    pub active_tool: String,
    pub started_ms: u64,
}
```

5）`start_session_turn` 里：删掉 `let max_steps = ...` 整行，`ActiveTaskInfo` 初始化删掉 `max_steps,`，调用 `run_turn_core` 删掉 `max_steps,` 实参。

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: start_session_turn 去掉 max_steps -->

```rust
        let rt = Arc::clone(self);
        let dirty_files = req.dirty_files;
        let enable_proxy = req.enable_package_proxy;
        let proxy_offline = req.proxy_offline_only;
        let mode = req.mode;

        self.active_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                task_id.clone(),
                ActiveTaskInfo {
                    task_id: task_id.clone(),
                    session_id: session_id.clone(),
                    title: session.title.clone(),
                    mode: mode.as_str().to_string(),
                    role: prepared.role_profile.name.clone(),
                    status: "running".to_string(),
                    current_step: 0,
                    active_tool: String::new(),
                    started_ms: now,
                },
            );
```

调用处只删一行：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: start_session_turn 调用 run_turn_core -->

```rust
                    &attached_image_paths,
                    &image_warnings,
                    enable_proxy,
                    proxy_offline,
```

6）`run_once` 里删掉 `let max_steps = ...` 整行和实参 `max_steps,`：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: run_once 调用 run_turn_core -->

```rust
        let res = self
            .run_turn_core(
                &task_id,
                None,
                ExecutionMode::Advisor,
                &cfg,
                &prepared,
                &[],
                &referenced_paths,
                &attached_image_paths,
                &image_warnings,
                req.enable_package_proxy,
                req.proxy_offline_only,
                cancel_flag,
                cancel_notify,
                &mut prov,
                None,
            )
            .await;
```

7）`run_turn_core` 签名删掉 `max_steps: u32,` 形参：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: AgentRuntime::run_turn_core 签名 -->

```rust
    #[allow(clippy::too_many_arguments)]
    async fn run_turn_core(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        mode: ExecutionMode,
        cfg: &AgentRuntimeConfig,
        prepared: &PreparedTurnContext,
        dirty_files: &[String],
        referenced_paths: &[String],
        attached_images: &[String],
        image_warnings: &[String],
        enable_package_proxy: bool,
        proxy_offline_only: bool,
        cancel_flag: Arc<AtomicBool>,
        cancel_notify: Arc<Notify>,
        prov: &mut TaskProvenance,
        mut session_opt: Option<&mut AgentSession>,
    ) -> Result<(), String> {
```

8）主循环开头：循环头改 `for step in 0u32.. {`，删掉 80% 步数提醒整块：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: run_turn_core 循环头与步数提醒 -->

```rust
        for step in 0u32.. {
            if cancel_flag.load(Ordering::SeqCst) {
                return Err(self.finish_cancelled(prov, session_id).await);
            }
            if pause_flag.load(Ordering::SeqCst) {
                if let Some(sess) = session_opt.as_deref_mut() {
                    sess.status = "paused".to_string();
                    sess.messages = prov.messages.clone();
                    sess.updated_ms = now_unix_ms();
                    let _ = self.save_session(sess);
                }
                self.finish_paused(prov, session_id).await;
                return Ok(());
            }

            let touched_snapshot: Vec<String> = session_opt
                .as_deref()
                .map(|s| s.touched_files.clone())
                .unwrap_or_default();
```

9）第一处 `step_progress` 事件去掉总数：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: run_turn_core 第一处 step_progress -->

```rust
            self.emit_event(
                task_id,
                "step_progress",
                &format!("步骤 {}", step + 1),
                &json!({
                    "session_id": session_id.unwrap_or(""),
                    "step": step + 1,
                    "active_context_tokens": active_context_tokens,
                    "context_window_tokens": context_window_tokens,
                }),
            );
```

10）`calls.is_empty()` 分支里的三处 `step + 1 < max_steps` 条件全部去掉。第一处是包住运行中插话（steers）的 `if step + 1 < max_steps { ... }`：把外层 `if` 去掉，里面整块保留并整体向左缩进一级（`continue` 现在直接属于 `if !steers.is_empty()`）：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: run_turn_core 插话注入去掉步数判断 -->

```rust
                let steers = self.drain_steer_messages(task_id).await;
                if !steers.is_empty() {
                    let injected = format!("[用户运行中补充指令]\n{}", steers.join("\n\n"));
                    prov.messages
                        .push(ChatMessage::text(ChatRole::User, injected.clone()));
                    if let Some(sess) = session_opt.as_deref_mut() {
                        sess.messages = prov.messages.clone();
                        sess.updated_ms = now_unix_ms();
                        let _ = self.save_session(sess);
                    }
                    readonly_repeat_counts.clear();
                    consecutive_same_failure.clear();
                    self.emit_event(
                        task_id,
                        "steer_applied",
                        "已将运行中插话注入上下文，继续处理",
                        &json!({
                            "session_id": session_id.unwrap_or(""),
                            "count": steers.len(),
                        }),
                    );
                    continue;
                }
```

第二处是自动验证提醒的条件：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: run_turn_core 自动验证提醒条件 -->

```rust
                if mode == ExecutionMode::Execute
                    && cfg.require_verification_before_finish
                    && matches!(verify_status, "unverified" | "failed")
                    && !verification_nudged
                {
```

第三处是项目停止钩子提醒的条件：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: run_turn_core 项目停止钩子条件 -->

```rust
                if mode == ExecutionMode::Execute
                    && cfg.enable_project_hooks
                    && !prov.modified_files.is_empty()
                    && !stop_hook_nudged
                    && let Some(feedback) = self
```

11）删掉循环后的 `max_steps_reached` 整段，只留 `Ok(())`：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: run_turn_core 循环收尾 -->

```rust
            if pause_flag.load(Ordering::SeqCst) && !cancel_flag.load(Ordering::SeqCst) {
                self.finish_paused(prov, session_id).await;
                return Ok(());
            }
        }

        // 循环没有步数上限，只能通过 return 离开；保留 Ok(()) 满足函数返回类型。
        Ok(())
    }
```

12）`emit_event` 里 `step_progress` 分支删掉同步 `max_steps` 的两行：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: AgentRuntime::emit_event 的 step_progress 分支 -->

```rust
                    "step_progress" => {
                        if let Some(step) = detail.get("step").and_then(Value::as_u64) {
                            info.current_step = step as u32;
                        }
                    }
```

13）批量清理 `runtime.rs` 测试里的 `max_steps` 字段：把文件里所有形如 `max_steps: Some(数字),` 的整行删掉（包括 4.4 新增的两条测试；改完应一条不剩，可用编辑器全局搜索确认）。

14）`fs_write_step_progress_and_multilang_project_context` 的断言改掉 `max_steps`：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tests::fs_write_step_progress_and_multilang_project_context 断言 -->

```rust
                Ok(Ok(ev)) if ev.task_id == task_id && ev.kind == "step_progress" => {
                    let v: Value = serde_json::from_str(&ev.detail_json).unwrap();
                    assert!(v.get("max_steps").is_none());
                    assert!(v["step"].as_u64().unwrap_or(0) >= 1);
                    assert!(v["active_context_tokens"].as_u64().unwrap_or(0) > 0);
                    assert!(v["context_window_tokens"].as_u64().unwrap_or(0) > 0);
                    saw_step_progress = true;
                }
```

15）`harnixd/src/agent.rs` 五处跟着改：

`handle_run` 构造 `AgentRunRequest`，删掉 `max_steps: None,`：

<!-- file: crates/harnixd/src/agent.rs -->
<!-- region: handle_run 构造 AgentRunRequest -->

```rust
            extra_instruction_files: Vec::new(),
            implementer_model: (!req.implementer_model.trim().is_empty())
                .then(|| req.implementer_model.clone()),
```

`handle_status` 构造 `AgentActiveTaskProto`：核心结构已经没了 `t.max_steps`，但协议字段阶段 3 才删，这里先填 `0` 占位：

<!-- file: crates/harnixd/src/agent.rs -->
<!-- region: handle_status 构造 AgentActiveTaskProto -->

```rust
                .map(|t| harnix_protocol::AgentActiveTaskProto {
                    task_id: t.task_id,
                    session_id: t.session_id,
                    title: t.title,
                    mode: t.mode,
                    role: t.role,
                    status: t.status,
                    current_step: t.current_step,
                    // 协议字段留到阶段 3 一起删，这里先占位。
                    max_steps: 0,
                    active_tool: t.active_tool,
                    started_ms: t.started_ms,
                })
```

`handle_session_turn` 构造 `SessionTurnRequest`，删掉 `max_steps: ...`：

<!-- file: crates/harnixd/src/agent.rs -->
<!-- region: handle_session_turn 构造 SessionTurnRequest -->

```rust
            extra_instruction_files: Vec::new(),
            dirty_files: req.dirty_files.clone(),
            implementer_model: None,
```

`map_agent_config` 删掉两行：

<!-- file: crates/harnixd/src/agent.rs -->
<!-- region: map_agent_config -->

```rust
        max_grants_per_task: cfg.max_grants_per_task,
        ignore_same_model_review_warning: cfg.ignore_same_model_review_warning,
```

`run_headless_agent_task` 构造 `SessionTurnRequest`，删掉 `max_steps: opts.max_steps,`：

<!-- file: crates/harnixd/src/agent.rs -->
<!-- region: run_headless_agent_task 构造 SessionTurnRequest -->

```rust
            extra_instruction_files: Vec::new(),
            dirty_files: Vec::new(),
            implementer_model: None,
```

16）`harnixd/tests/m4b2b_tools_context.rs` 里只有一处 `SessionTurnRequest` 还带 `max_steps`（取消测试，约 645 行），删掉这一行（其余 `max_steps: 10` 之类是协议结构体 `AgentSessionTurnReq` 的字段，阶段 2 才处理）：

<!-- file: crates/harnixd/tests/m4b2b_tools_context.rs -->
<!-- region: cancel_during_command_skips_queued_edit 中 SessionTurnRequest -->

```rust
            extra_instruction_files: vec![],
            dirty_files: vec![],
            implementer_model: None,
```

改到这一步，`cargo test -p harnix-agent` 和 `cargo test -p harnixd --test m4b2b_tools_context long_session_over_30_steps_with_compaction_and_recovery` 应该都通过（此时 `m4b2d` 的预算告警断言会失败，Task 6 再修）。

### 4.6 三个子代理工具去掉步数上限（Task 4）

1）`tool_subagent_review`：删掉读 `max_steps` 的代码块：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tool_subagent_review 去掉 max_steps 参数读取 -->

```rust
        let focus = args
            .get("focus")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("逻辑错误、安全边界、并发风险与缺失测试");

        let prepared = self.prepare_turn_context(
```

`subagent_started` 的审计和事件 detail 都删掉 `"max_steps": max_steps,`：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tool_subagent_review subagent_started 事件 -->

```rust
        let _ = self.audit.lock().await.append(
            "subagent_started",
            task_id,
            json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": "review",
                "scope": scope,
                "focus": focus,
            }),
        );
        self.emit_event(
            task_id,
            "subagent_started",
            &format!("启动独立审查子代理（范围 `{scope}`）"),
            &json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": "review",
                "scope": scope,
            }),
        );
```

循环头改成 `for step in 0u32.. {`：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tool_subagent_review 循环头 -->

```rust
        for step in 0u32.. {
            if cancel_flag
                .as_ref()
                .is_some_and(|f| f.load(Ordering::Relaxed))
            {
                sub_err = Some("用户已取消审查子代理".to_string());
                break;
            }
```

删掉循环末尾的 `if step + 1 == max_steps { ... }`，并保留外层 `for` 的右花括号：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tool_subagent_review 循环尾 -->

```rust
            sub_messages.push(ChatMessage {
                role: ChatRole::Tool,
                content: tool_blocks,
            });
        }

        prov.total_input_tokens = prov.total_input_tokens.saturating_add(sub_in);
```

2）`tool_subagent_worktree`：同样四步。

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tool_subagent_worktree 去掉 max_steps 参数读取 -->

```rust
        let scope = args
            .get("scope")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or(".");
```

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tool_subagent_worktree subagent_started 事件 -->

```rust
        let _ = self.audit.lock().await.append(
            "subagent_started",
            task_id,
            json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": "worktree",
                "scope": scope,
            }),
        );
        self.emit_event(
            task_id,
            "subagent_started",
            &format!("启动隔离工作树子任务（范围 `{scope}`）"),
            &json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "kind": "worktree",
                "scope": scope,
            }),
        );
```

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tool_subagent_worktree 循环头 -->

```rust
        for step in 0u32.. {
            if cancel_flag
                .as_ref()
                .is_some_and(|f| f.load(Ordering::Relaxed))
            {
                sub_err = Some("用户已取消隔离子任务".to_string());
                break;
            }
```

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tool_subagent_worktree 循环尾 -->

```rust
            sub_messages.push(ChatMessage {
                role: ChatRole::Tool,
                content: tool_blocks,
            });
        }
        child_rt.shutdown().await;
```

3）`tool_subagent_explore`：同样四步。

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tool_subagent_explore 去掉 max_steps 参数读取 -->

```rust
        if ensure_inside_workspace(&self.workspace_canon, Path::new(scope)).is_none() {
            return Err(format!("权限拒绝：探索范围 `{scope}` 越出工作区或不存在"));
        }

        let sub_cfg = match active_provider {
```

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tool_subagent_explore subagent_started 事件 -->

```rust
        let sub_id = format!("sub-explore-{}", now_unix_ms());
        self.emit_event(
            task_id,
            "subagent_started",
            &format!("启动只读探索子代理: {query}"),
            &json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "scope": scope,
                "model": format!("{}/{}", sub_cfg.id, sub_cfg.model),
            }),
        );
        let _ = self.audit.lock().await.append(
            "subagent_started",
            task_id,
            json!({
                "session_id": session_id.unwrap_or(""),
                "subagent_id": sub_id,
                "scope": scope,
                "query": query,
            }),
        );
```

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tool_subagent_explore 循环头 -->

```rust
        for step in 0u32.. {
            if cancel_flag
                .as_ref()
                .is_some_and(|f| f.load(Ordering::SeqCst))
            {
                sub_err = Some("用户已取消，已中止只读探索子代理".to_string());
                break;
            }
```

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tool_subagent_explore 循环尾 -->

```rust
            sub_messages.push(ChatMessage {
                role: ChatRole::Tool,
                content: tool_blocks,
            });
        }

        prov.total_input_tokens = prov.total_input_tokens.saturating_add(sub_in);
```

4）工具定义 `agent_tool_specs` 里三个子代理的 JSON Schema 删掉 `max_steps` 属性：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: agent_tool_specs 三个子代理工具定义 -->

```rust
        ToolSpec {
            name: "subagent_explore".to_string(),
            description: "启动独立的只读探索子代理调研代码库（仅含读取/搜索/LSP 工具，不可写文件或跑命令），用于大范围摸清结构并避免主上下文膨胀".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "需要子代理调研清楚的具体问题" },
                    "scope": { "type": "string", "description": "优先探索的工作区相对子目录，默认 ." }
                },
                "required": ["query"]
            }),
        },
        ToolSpec {
            name: "subagent_review".to_string(),
            description: "启动独立的只读代码审查子代理（沿用 reviewer 角色模型），按阻塞/风险/建议输出 file:line 审查结论。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "description": "可选审查目录或文件，默认 ." },
                    "focus": { "type": "string", "description": "审查重点说明，可选" }
                }
            }),
        },
        ToolSpec {
            name: "subagent_worktree".to_string(),
            description: "在独立临时 Git Worktree 中执行可写子任务，结束后自动清理工作树，并将所有改动安全转为父工作区的待审补丁队列（不直接改主工作区）。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "要交给隔离工作树完成的子任务描述" },
                    "scope": { "type": "string", "description": "范围提示，可选" }
                },
                "required": ["task"]
            }),
        },
```

5）现有测试里给子代理传的 `max_steps` 入参删掉（三处）：

`subagent_explore` 的调用参数（约 16547 行）：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tests subagent_explore 调用参数 -->

```rust
                            {"id": "se1", "type": "function", "function": {"name": "subagent_explore", "arguments": "{\"query\":\"find NEEDLE_SUB\",\"scope\":\"sub\"}"}}
```

`subagent_review` 的调用参数（约 18907 行）：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tests subagent_review 调用参数 -->

```rust
                &json!({"scope": ".", "focus": "tests"}),
```

`subagent_worktree` 的调用参数（约 18927 行）：

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tests subagent_worktree 调用参数 -->

```rust
                &json!({"task": "change return to 42"}),
```

6）新增两条测试，放在 `subagent_review_and_worktree_isolate_edits_into_pending_patches` 之后、`code_index_query_runs_in_plan_mode_and_blocks_escape` 之前。第一条验证三个子代理工具的 schema 里都没有 `max_steps`；第二条让 `subagent_explore` 连做 8 步只读调用再给摘要（超过旧默认 6 步、也超过旧 clamp 上限 8），断言完成且 `steps == 9`。既有那条多合一测试保持 2 步脚本不动，免得牵动它的一串 Token 求和断言。

<!-- file: crates/harnix-agent/src/runtime.rs -->
<!-- region: tests（新增 subagent_tool_schemas_have_no_max_steps 与 subagent_explore_past_old_step_cap_completes） -->

```rust
    #[test]
    fn subagent_tool_schemas_have_no_max_steps() {
        let specs = agent_tool_specs(ExecutionMode::Execute);
        let sub_specs: Vec<_> = specs
            .iter()
            .filter(|t| t.name.starts_with("subagent_"))
            .collect();
        assert_eq!(sub_specs.len(), 3);
        for spec in &sub_specs {
            assert!(
                spec.input_schema["properties"].get("max_steps").is_none(),
                "{} 不应再暴露 max_steps",
                spec.name
            );
        }
    }

    #[tokio::test]
    async fn subagent_explore_past_old_step_cap_completes() {
        let root = temp_test_dir("subexplore-unbounded");
        let _ = fs::remove_dir_all(&root);
        let ws = root.join("ws");
        fs::create_dir_all(&ws).unwrap();
        for i in 1..=8 {
            fs::write(
                ws.join(format!("f{i}.rs")),
                format!("pub const V{i}: u32 = {i};\n"),
            )
            .unwrap();
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            for step in 0..9 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 8192];
                let _ = sock.read(&mut buf).await;
                let payload = if step < 8 {
                    json!({
                        "choices": [{
                            "message": {
                                "content": "",
                                "tool_calls": [{
                                    "id": format!("e{}", step + 1),
                                    "type": "function",
                                    "function": {
                                        "name": "fs_read",
                                        "arguments": format!("{{\"path\":\"f{}.rs\"}}", step + 1)
                                    }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }],
                        "usage": { "prompt_tokens": 10, "completion_tokens": 5 }
                    })
                } else {
                    json!({
                        "choices": [{
                            "message": { "content": "SUMMARY_SUBAGENT_OK" },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 12, "completion_tokens": 6 }
                    })
                }
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });

        let cfg = AgentRuntimeConfig {
            default_provider: "custom".into(),
            default_model: "mock".into(),
            base_url: Some(format!("http://{addr}/v1")),
            egress_mode: DataEgressMode::LocalOnly,
            ..Default::default()
        };
        let rt = AgentRuntime::open(
            ws.clone(),
            root.join("state"),
            root.join("cp.json"),
            cfg.clone(),
        )
        .unwrap();
        let active_provider = ProviderConfig::from_preset_or_default(
            "custom",
            Some("mock"),
            Some(&format!("http://{addr}/v1")),
            String::new(),
            DataEgressMode::LocalOnly,
        );
        let mut prov = TaskProvenance {
            task_id: "t-subexplore".into(),
            workspace_root: ws.display().to_string(),
            role: "implementer".into(),
            prompt: "test".into(),
            model_binding: ModelBinding {
                provider: "custom".into(),
                model: "mock".into(),
                source_layer: "default".into(),
                fallbacks: vec![],
                warnings: vec![],
            },
            egress_mode: DataEgressMode::LocalOnly,
            loaded_instructions: vec![],
            degradations: vec![],
            messages: vec![],
            tool_records: vec![],
            patch_ids: vec![],
            snapshot_ids: vec![],
            assistant_summary: String::new(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            total_cache_read_tokens: 0,
            total_cache_write_tokens: 0,
            status: "running".into(),
            error: None,
            created_ms: now_unix_ms(),
            finished_ms: None,
            task_plan: vec![],
            modified_files: vec![],
            verification_status: "none".into(),
            last_verification_command: None,
            session_id: None,
        };
        let mut rx = rt.subscribe();
        let rec = rt
            .execute_agent_tool_with_provider(
                "t-subexplore",
                None,
                ExecutionMode::Plan,
                "s1",
                "subagent_explore",
                &json!({"query": "读取全部 8 个文件", "scope": "."}),
                &cfg,
                &[],
                None,
                None,
                Some(&active_provider),
                &mut prov,
            )
            .await;
        assert!(!rec.is_error, "{}", rec.output);
        assert!(rec.output.contains("SUMMARY_SUBAGENT_OK"), "{}", rec.output);
        assert!(rec.output.contains("9 步"), "{}", rec.output);

        let mut completed_steps = None;
        while let Ok(ev) = rx.try_recv() {
            if ev.kind == "subagent_completed" {
                let v: Value = serde_json::from_str(&ev.detail_json).unwrap();
                completed_steps = v["steps"].as_u64();
            }
        }
        assert_eq!(completed_steps, Some(9));
        rt.shutdown().await;
        let _ = fs::remove_dir_all(&root);
    }
```

### 4.7 无头入口删掉 `--max-steps`（Task 5）

1）`harnixd/src/main.rs` 只有 256 行，下面是改完后的整份文件（用法说明删掉 `[--max-steps <n>]`，删掉变量、解析分支和初始化字段）：

<!-- file: crates/harnixd/src/main.rs -->

```rust
//! Harnix 服务端二进制入口。

use std::env;
use std::io;
use std::path::PathBuf;
use std::process;

use harnixd::agent::{HeadlessAgentRunOptions, run_headless_agent_task};
use harnixd::{DaemonConfig, ensure_daemon_running, run_daemon, run_health_check};

fn print_usage(bin: &str) {
    eprintln!(
        "用法:\n  {bin} [--runtime-dir <dir>] [--exit-with-clients]\n  {bin} --health-check [--runtime-dir <dir>]\n  {bin} --ensure-daemon [--runtime-dir <dir>]\n  {bin} --agent-run --workspace <dir> --prompt <text> [--image <path> ...] [--session-id <id>] [--provider <id>] [--model <id>] [--base-url <url>] [--api-key-env <VAR>] [--use-saved-credentials] [--egress local_only|client_proxy|cloud_direct] [--mode plan|advisor|execute] [--out <file>] [--require-verification] [--runtime-dir <dir>]"
    );
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = env::args().collect();
    let bin = args.first().map(String::as_str).unwrap_or("harnixd");

    let mut runtime_dir: Option<PathBuf> = None;
    let mut exit_with_clients = false;
    let mut health_check = false;
    let mut ensure_daemon = false;
    let mut agent_run = false;
    let mut ws_dir: Option<PathBuf> = None;
    let mut prompt: Option<String> = None;
    let mut provider = String::new();
    let mut model = String::new();
    let mut base_url: Option<String> = None;
    let mut api_key_env: Option<String> = None;
    let mut egress = "local_only".to_string();
    let mut exec_mode = "execute".to_string();
    let mut out_path: Option<PathBuf> = None;
    let mut require_verification = false;
    let mut use_saved_credentials = false;
    let mut session_id: Option<String> = None;
    let mut image_paths: Vec<String> = Vec::new();

    let mut i = 1;
    while i < args.len() {
        let take_val = |flag: &str, idx: usize| -> String {
            if idx + 1 >= args.len() {
                eprintln!("缺少 {flag} 参数值");
                process::exit(2);
            }
            args[idx + 1].clone()
        };
        match args[i].as_str() {
            "--runtime-dir" => {
                runtime_dir = Some(PathBuf::from(take_val("--runtime-dir", i)));
                i += 2;
            }
            "--exit-with-clients" => {
                exit_with_clients = true;
                i += 1;
            }
            "--health-check" => {
                health_check = true;
                i += 1;
            }
            "--ensure-daemon" => {
                ensure_daemon = true;
                i += 1;
            }
            "--agent-run" => {
                agent_run = true;
                i += 1;
            }
            "--workspace" => {
                ws_dir = Some(PathBuf::from(take_val("--workspace", i)));
                i += 2;
            }
            "--prompt" => {
                prompt = Some(take_val("--prompt", i));
                i += 2;
            }
            "--provider" => {
                provider = take_val("--provider", i);
                i += 2;
            }
            "--model" => {
                model = take_val("--model", i);
                i += 2;
            }
            "--base-url" => {
                base_url = Some(take_val("--base-url", i));
                i += 2;
            }
            "--api-key-env" => {
                api_key_env = Some(take_val("--api-key-env", i));
                i += 2;
            }
            "--egress" => {
                egress = take_val("--egress", i);
                i += 2;
            }
            "--mode" => {
                exec_mode = take_val("--mode", i);
                i += 2;
            }
            "--out" => {
                out_path = Some(PathBuf::from(take_val("--out", i)));
                i += 2;
            }
            "--require-verification" => {
                require_verification = true;
                i += 1;
            }
            "--use-saved-credentials" => {
                use_saved_credentials = true;
                i += 1;
            }
            "--session-id" => {
                session_id = Some(take_val("--session-id", i));
                i += 2;
            }
            "--image" => {
                image_paths.push(take_val("--image", i));
                i += 2;
            }
            "-h" | "--help" => {
                print_usage(bin);
                return;
            }
            other => {
                eprintln!("未知参数: {other}");
                print_usage(bin);
                process::exit(2);
            }
        }
    }

    if agent_run {
        let Some(workspace_root) = ws_dir else {
            eprintln!("--agent-run 需要指定 --workspace <dir>");
            process::exit(2);
        };
        let Some(prompt_text) = prompt else {
            eprintln!("--agent-run 需要指定 --prompt <text>");
            process::exit(2);
        };
        let Some(egress_mode) = harnix_agent::DataEgressMode::parse_str(&egress) else {
            eprintln!("未知 --egress 值: {egress}");
            process::exit(2);
        };
        let Some(mode) = harnix_agent::ExecutionMode::parse_str(&exec_mode) else {
            eprintln!("未知 --mode 值: {exec_mode}（支持 plan / advisor / execute）");
            process::exit(2);
        };
        let rt_dir = runtime_dir.unwrap_or_else(|| {
            std::env::temp_dir().join(format!("harnixd-agent-run-{}", process::id()))
        });
        match run_headless_agent_task(HeadlessAgentRunOptions {
            workspace_root,
            runtime_dir: rt_dir,
            prompt: prompt_text,
            provider,
            model,
            base_url,
            api_key_env,
            egress_mode,
            mode,
            role: "implementer".to_string(),
            out_path,
            require_verification,
            use_saved_credentials,
            session_id,
            image_paths,
        })
        .await
        {
            Ok(prov) => {
                println!(
                    "session={} status={} steps={} tools={} tokens={}/{} cache_read={}",
                    prov.session_id.as_deref().unwrap_or(""),
                    prov.status,
                    prov.messages
                        .iter()
                        .filter(|m| m.role == harnix_agent::ChatRole::Assistant)
                        .count(),
                    prov.tool_records.len(),
                    prov.total_input_tokens,
                    prov.total_output_tokens,
                    prov.total_cache_read_tokens
                );
                if prov.status != "completed" {
                    process::exit(1);
                }
                return;
            }
            Err(err) => {
                eprintln!("agent-run 失败: {err}");
                process::exit(1);
            }
        }
    }

    let config = match runtime_dir {
        Some(dir) => DaemonConfig {
            runtime_dir: dir,
            exit_with_clients,
        },
        None => match DaemonConfig::with_default_dir(exit_with_clients) {
            Ok(cfg) => cfg,
            Err(err) => {
                eprintln!("定位运行目录失败: {err}");
                process::exit(1);
            }
        },
    };

    let result: io::Result<()> = if ensure_daemon {
        match ensure_daemon_running(&config.runtime_dir).await {
            Ok(info) => {
                println!("{}", info.to_json_line());
                Ok(())
            }
            Err(err) => Err(err),
        }
    } else if health_check {
        match run_health_check(&config.runtime_dir).await {
            Ok(info) => {
                println!(
                    "healthy pid={} version={} proto={} os={}/{} uptime_ms={}",
                    info.pid,
                    info.version,
                    info.protocol_version,
                    info.os,
                    info.arch,
                    info.uptime_ms
                );
                Ok(())
            }
            Err(err) => Err(err),
        }
    } else {
        run_daemon(config).await
    };

    if let Err(err) = result {
        eprintln!("harnixd 运行失败: {err}");
        process::exit(1);
    }
}
```

2）`harnixd/src/agent.rs` 里 `HeadlessAgentRunOptions` 删掉 `pub max_steps: Option<u32>,`：

<!-- file: crates/harnixd/src/agent.rs -->
<!-- region: struct HeadlessAgentRunOptions -->

```rust
/// 无头 Agent 运行参数（供 `harnixd --agent-run` 与评测脚本复用真实沙箱/LSP）。
#[derive(Debug, Clone)]
pub struct HeadlessAgentRunOptions {
    pub workspace_root: PathBuf,
    pub runtime_dir: PathBuf,
    pub prompt: String,
    pub provider: String,
    pub model: String,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    pub egress_mode: DataEgressMode,
    pub mode: harnix_agent::ExecutionMode,
    pub role: String,
    pub out_path: Option<PathBuf>,
    pub require_verification: bool,
    pub use_saved_credentials: bool,
    pub session_id: Option<String>,
    pub image_paths: Vec<String>,
}
```

3）`harnixd/tests/m4b2b_tools_context.rs` 里所有 `HeadlessAgentRunOptions` 字面量删掉 `max_steps: Some(...)` 整行，共 9 处（约 740、763、834、1056、1326、1524、1675、1779、2071 行）。其中长会话测试那处是 `max_steps: Some(40),`：删掉后循环没有步数上限，它的 32 步脚本仍能跑完并断言 `assistant_steps >= 32`。示意一处（其余八处同样只删这一行）：

<!-- file: crates/harnixd/tests/m4b2b_tools_context.rs -->
<!-- region: long_session_over_30_steps… 中 HeadlessAgentRunOptions -->

```rust
        mode: harnix_agent::ExecutionMode::Execute,
        role: "implementer".into(),
        out_path: None,
        require_verification: false,
```

### 4.8 更新 `m4b2d` 的预算告警断言（Task 6）

主循环和 Provider 都不再发 `budget_warning`，所以这条断言要删掉，测试名和注释也跟着改。

1）文件头注释改成四项（删掉 FR-F24 那条，第 2 条去掉“步数/Token 预算”）：

<!-- file: crates/harnixd/tests/m4b2d_role_routing.rs -->
<!-- region: 文件头注释 -->

```rust
//! M4b-2d 角色化模型路由（D26 / FR-F17~F26）端到端验收测试：
//! 1. 加载 `.harnix/agents/auditor.md` 自定义角色并与 5 个内置角色一起通过 `AgentProviderConfigResp.roles` 返回；
//! 2. 通过 `AgentProviderConfigReq(save_roles=true)` 保存角色绑定、备用链与同模型提醒开关，验证按角色路由到不同模型与对应 `credentials.json` 密钥；
//! 3. FR-F25 备用模型回退：主模型连续返回 HTTP 503 后自动切换至备用模型端点完成任务，发出 `model_fallback` 事件并写入审计日志；
//! 4. FR-F26 同模型软提示：同模型 `reviewer` + `implementer` 发出 `role_warning`，开启 `ignore_same_model_review_warning=true` 后抑制。
```

2）测试函数改名（把 `_budget_` 去掉）：

<!-- file: crates/harnixd/tests/m4b2d_role_routing.rs -->
<!-- region: 测试函数声明 -->

```rust
#[tokio::test]
async fn m4b2d_role_routing_fallback_and_warnings_e2e() {
```

3）Mock A 注释里删掉 `budget test` 和 `步数达到 2/2 -> 触发 budget_warning`：

<!-- file: crates/harnixd/tests/m4b2d_role_routing.rs -->
<!-- region: Mock A 注释 -->

```rust
    // Mock A（主 DeepSeek / Implementer / 同模型 Reviewer）：
    // req 0: implementer turn (fs_read tool call)
    // req 1: implementer turn (final text)
    // req 2: reviewer same-model turn (触发 role_warning)
    // req 3: reviewer same-model turn after ignore=true (无 role_warning)
```

4）步骤 3 的注释改成不带 FR-F24 的说法：

<!-- file: crates/harnixd/tests/m4b2d_role_routing.rs -->
<!-- region: 步骤 3 注释 -->

```rust
    // 3. 在同一会话先跑 implementer，再跑同模型 reviewer（触发 FR-F26 role_warning）
```

5）删掉 `budget_warning` 断言块（紧跟在 `assert_eq!(impl_done.kind, "task_completed");` 后面那段 `assert!( events... budget_warning ...)`）：

<!-- file: crates/harnixd/tests/m4b2d_role_routing.rs -->
<!-- region: implementer 完成后断言 -->

```rust
    let impl_done = wait_for_task_done(&events, &t_impl.task_id).await;
    assert_eq!(impl_done.kind, "task_completed");

    let t_rev1 = match rpc(
```

## 5. 先自己跑一遍

按顺序执行，每一步都应通过再走下一步：

```powershell
cargo test -p harnix-agent roles::
cargo test -p harnix-agent token_usage_over_old_budget_does_not_fuse
cargo test -p harnix-agent more_than_40_model_calls_do_not_fuse
cargo test -p harnix-agent subagent_tool_schemas_have_no_max_steps
cargo test -p harnix-agent subagent_explore_past_old_step_cap_completes
cargo test -p harnix-agent fs_write_step_progress_and_multilang_project_context
cargo test -p harnixd --test m4b2b_tools_context long_session_over_30_steps_with_compaction_and_recovery
cargo test -p harnixd --test m4b2d_role_routing m4b2d_role_routing_fallback_and_warnings_e2e
```

预期每条最后都是 `test result: ok.`（`1 passed` 或该过滤条件下若干条）。然后跑三条全量命令：

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-features
```

预期：前两条无输出或只退出码 0；最后一条所有测试 `ok`，`0 failed`。第一次全量编译会比较久。

## 6. 验收清单

| # | 检查 | 命令 | 通过标准 |
|---|---|---|---|
| 1 | 角色模板旧键被忽略 | `cargo test -p harnix-agent roles::tests::frontmatter_fallbacks_and_capability_warnings` | `1 passed`，序列化结果里没有 `max_steps` |
| 2 | 超过 50 万 Token 不熔断 | `cargo test -p harnix-agent token_usage_over_old_budget_does_not_fuse` | `1 passed`，任务 `completed` 且 `total_input_tokens >= 600_000` |
| 3 | 超过 40 次调用不熔断 | `cargo test -p harnix-agent more_than_40_model_calls_do_not_fuse` | `1 passed`，助手消息 ≥ 42 |
| 4 | 子代理 schema 无步数参数 | `cargo test -p harnix-agent subagent_tool_schemas_have_no_max_steps` | `1 passed` |
| 5 | 子代理超过旧 8 步上限仍完成 | `cargo test -p harnix-agent subagent_explore_past_old_step_cap_completes` | `1 passed`，输出含 `SUMMARY_SUBAGENT_OK` 与 `9 步`，事件 `steps == 9` |
| 6 | 主任务循环不再带 `max_steps` 事件字段 | `cargo test -p harnix-agent fs_write_step_progress_and_multilang_project_context` | `1 passed`，`step_progress` detail 没有 `max_steps` |
| 7 | 32 步长会话不截断 | `cargo test -p harnixd --test m4b2b_tools_context long_session_over_30_steps_with_compaction_and_recovery` | `1 passed`（去掉 `Some(40)` 后仍 `assistant_steps >= 32`） |
| 8 | 角色路由端到端 | `cargo test -p harnixd --test m4b2d_role_routing m4b2d_role_routing_fallback_and_warnings_e2e` | `1 passed` |
| 9 | 反例：无头入口不再认 `--max-steps` | `cargo run -q -p harnixd -- --max-steps 3` | 退出码 2，stderr 首行 `未知参数: --max-steps` |
| 10 | 反例：`harnix-agent` 源码里不再有旧熔断/截断代码 | `rg "max_steps_reached|budget_warning|TASK_TOKEN_BUDGET_EXCEEDED|TASK_CALL_LIMIT_EXCEEDED" crates/harnix-agent/src crates/harnixd/src` | 无任何输出（`rg` 退出码 1） |
| 11 | 反例：`runtime.rs` 不再出现 `max_steps` | `rg "max_steps" crates/harnix-agent/src/runtime.rs` | 无任何输出（`rg` 退出码 1；`roles.rs` 里只允许剩测试 fixture 里那一行 `max_steps: 24`） |
| 12 | 反例：`provider.rs` 不再有任务级计数与上限 | `rg "task_token_budget|task_call_limit|calls_used|tokens_used" crates/harnix-agent/src/provider.rs` | 无任何输出（`rg` 退出码 1） |
| 13 | 格式、clippy、全量测试 | `cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace --all-features` | 三条都退出码 0，全量测试 `0 failed` |

第 9 条说明：`--max-steps` 分支删除后会落进 `other =>` 未知参数分支，所以报“未知参数”并以 2 退出，不是崩溃。

## 7. 常见错误

| 症状 | 原因 | 处理 |
|---|---|---|
| `unused_mut` 报错在 `let mut sub_cfg`、`let mut next_resilient` | 删掉预算赋值后变量不再被改 | 按 4.3 片段改回 `let sub_cfg`，并把 `next_resilient` 两行替换成直接赋值 `active_resilient = ...` |
| 循环后提示 unreachable 或函数缺返回值 | 删 `max_steps_reached` 时把 `Ok(())` 也删了，或忘了 `}` 配平 | 按 4.5 第 11 条保留 `Ok(())` 与函数右花括号 |
| `step + 1 < max_steps` 删完括号不配对 | 插话注入那处是 `if` 外壳包着一大段，另外两处只是多一行条件 | 按 4.5 第 10 条三段分别改；插话块要去掉一层缩进 |
| `calls.is_empty()` 分支缩进后 clippy 报 `needless_return` 或格式错 | 删外层 `if` 后未整体左移缩进 | 运行 `cargo fmt` 前先按片段对齐；最后 `cargo fmt --all` 收尾 |
| 新测试编译报 `no field max_steps` | 4.4 的两条测试是在有字段时写的，4.5 第 13 条的批量替换没覆盖到它们 | 全文件搜 `max_steps: Some(`，一条不留 |
| 子代理新测试卡在 `await` 超时 | mock 端口只准备了 8 条回复或工具名不是只读工具 | 必须是 8 条 `fs_read` 工具调用 + 第 9 条摘要，共 9 次 HTTP 请求 |
| `subagent_tool_schemas_have_no_max_steps` 报 `properties` 不是对象 | `input_schema["properties"]` 取到 `Null` 时 `.get()` 返回 `None` 也会过；如果报错说明 `specs` 为空或数量不是 3 | 确认 `agent_tool_specs(ExecutionMode::Execute)` 里三个子代理都在 |

## 8. 阶段检查点

- [ ] `crates/harnix-agent/src/roles.rs` 中 `RoleProfile`、`ParsedRoleFrontmatter` 没有 `max_steps`；测试 `frontmatter_fallbacks_and_capability_warnings` 存在且通过
- [ ] `crates/harnix-agent/src/provider.rs` 中 `ResilientProvider` 只有 `config` 字段；`ProviderConfig` 没有 `task_token_budget` / `task_call_limit`
- [ ] `crates/harnix-agent/src/runtime.rs` 中主循环为 `for step in 0u32.. {`，三个子代理循环也同为 `0u32..`；`run_turn_core` 签名没有 `max_steps`；`SessionTurnRequest` / `AgentRunRequest` / `AgentRuntimeConfig` / `ActiveTaskInfo` 都没有 `max_steps` 相关字段
- [ ] `runtime.rs` 测试新增 `token_usage_over_old_budget_does_not_fuse`、`more_than_40_model_calls_do_not_fuse`、`subagent_tool_schemas_have_no_max_steps`、`subagent_explore_past_old_step_cap_completes`
- [ ] `crates/harnixd/src/main.rs` 没有 `--max-steps`；`HeadlessAgentRunOptions` 没有 `max_steps`
- [ ] `crates/harnixd/tests/m4b2b_tools_context.rs` 的 9 处 `HeadlessAgentRunOptions` 和 1 处 `SessionTurnRequest` 不再带 `max_steps`
- [ ] `crates/harnixd/tests/m4b2d_role_routing.rs` 测试改名为 `m4b2d_role_routing_fallback_and_warnings_e2e`，无 `budget_warning` 断言
- [ ] 验收清单 1–13 条全部通过