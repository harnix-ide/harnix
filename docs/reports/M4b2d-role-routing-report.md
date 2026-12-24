# M4b-2d 角色化模型路由与备用回退验收报告

> 历史记录：以下内容描述当时版本；文中提到的任务步数/Token 上限、预算告警与 `harnix-resume` 入口已按 D70（2026-12-24）取消。

## 完成内容

1. **配置体系扩展（`crates/harnix-workspace/src/config.rs`）**
   - `AgentConfig` 新增 `role_fallbacks`、`task_token_budget`（范围 `1_000..=10_000_000`，默认 `500_000`）与 `ignore_same_model_review_warning`（默认 `false`），同步更新 JSON Schema、校验与单元测试。

2. **角色模板与能力校验（`crates/harnix-agent/src/roles.rs`）**
   - `RoleProfile` 新增 `fallbacks` 与 `max_steps`，支持从 `.harnix/agents/*.md` YAML Frontmatter 解析 `model`、`fallbacks`、`max_steps`。
   - `resolve_model_binding` 实现备用模型链去重、FR-F26 同模型软提示忽略开关；新增 `parse_provider_model_target`（兼容 `[provider::]model[@base_url]`）与 `check_role_model_capabilities`（FR-F20 非阻断提示）。

3. **运行时按角色鉴权、备用回退与预算告警（`crates/harnix-agent/src/runtime.rs`）**
   - 按 D26 最终解析出的目标 Provider 独立检索 `0600` `credentials.json` 与环境变量，不再用默认 Provider 密钥误覆盖其它 Provider。
   - 在单步/Token 消耗达到上限 80% 时发出 `budget_warning` 事件（FR-F24）；主模型返回非取消/非上下文超长/非预算熔断类错误时，按备用链自动切换（FR-F25），发出 `model_fallback` 事件并写入防篡改审计日志与溯源记录；同会话记录 `last_implementer_model`，供 `reviewer` 触发 FR-F26 提示。

4. **协议与桌面端设置界面（`harnix-protocol` / `harnixd` / `harnix-desktop`）**
   - 扩展 `AgentProviderConfigReq`/`Resp` 携带角色路由配置、步数/Token 预算与生效解析快照（含 `.harnix/agents/*.md` 自定义角色）。
   - 桌面端「设置 -> 模型」新增「角色模型路由（D26 / .harnix/agents/*.md）」面板，底部输入框展示当前角色路由后的有效模型并在未显式覆盖时由服务端按 D26 路由，事件流接收 `model_fallback`、`role_warning`、`budget_warning` 提示。

## 验收结果

- `cargo fmt --all -- --check`：通过
- `cargo clippy --offline --workspace --all-targets -- -D warnings`：通过
- 全工作区单元测试与 `harnixd` 端到端集成测试（含 `m4b2d_role_routing`）：全部通过
