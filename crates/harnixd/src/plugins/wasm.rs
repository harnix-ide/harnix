//! 服务端 L2 WASM 插件集成：授权校验的宿主回调、D60 出口拦截、私有 KV、150ms 事件去抖与 ToolSearch 接入。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use harnix_agent::provider::ToolSpec;
use harnix_plugin::manifest::CapabilityDecl;
use harnix_plugin::ui::{
    SemanticTone, UiNode, UiPrimitive, UiSlot, UiViewIdentity, UiViewSnapshot, parse_snapshot_json,
    validate_snapshot,
};
use harnix_plugin::{
    Action, AgentLimits, CallContext, CapabilityGrant, Decision, HandlerKind, InstanceRef,
    PackageRef, decide_with_reason,
};
use harnix_plugin_sdk::{
    FileSlice, HookDecision, HookEvent, HostEvent, Kv, ToolCall, ToolOutput, UiActionPayload,
};
use harnix_plugin_wasm::host::BoxFuture;
use harnix_plugin_wasm::{
    FaultCircuitBreaker, HostBackend, WasmEngine, WasmLimits, WasmPluginInstance,
};
use serde_json::json;

use super::PluginError;
use super::journal::AuditJournal;
use super::sandbox::plugin_private_dir;
use super::store::Store;
use super::ui::PluginUiHost;

/// 宿主事件批处理去抖窗口（150ms）。
pub const EVENT_BATCH_DEBOUNCE_MS: u64 = 150;

/// 事件作用域身份（按工作区、插件、实例与代次严格隔离）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventScopeKey {
    pub workspace_root: PathBuf,
    pub plugin_id: String,
    pub instance_id: String,
    pub generation: u64,
}

#[derive(Debug, Clone)]
pub struct PendingHostEvent {
    pub kind: String,
    pub timestamp_ms: u64,
    pub payload_json: String,
}

struct ScopeQueue {
    first_enqueued_at: Instant,
    events: VecDeque<PendingHostEvent>,
}

/// 150ms 去抖的插件事件批处理器。
#[derive(Default)]
pub struct PluginEventBatcher {
    queues: Mutex<BTreeMap<EventScopeKey, ScopeQueue>>,
}

impl PluginEventBatcher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enqueue(&self, scope: EventScopeKey, event: PendingHostEvent, now: Instant) {
        let limits = WasmLimits::default();
        if event.payload_json.len() + event.kind.len()
            > limits.max_response_bytes / limits.max_batch_items
        {
            return;
        }
        let mut queues = self.queues.lock().unwrap();
        let entry = queues.entry(scope).or_insert_with(|| ScopeQueue {
            first_enqueued_at: now,
            events: VecDeque::new(),
        });
        if entry.events.len() >= limits.max_batch_items {
            entry.events.pop_front();
        }
        entry.events.push_back(event);
    }

    /// 取出已到达 150ms 去抖窗口的事件批次。
    pub fn take_ready(&self, now: Instant) -> Vec<(EventScopeKey, Vec<PendingHostEvent>)> {
        self.take_ready_for(now, None)
    }

    pub fn take_ready_for(
        &self,
        now: Instant,
        workspace: Option<&Path>,
    ) -> Vec<(EventScopeKey, Vec<PendingHostEvent>)> {
        let window = Duration::from_millis(EVENT_BATCH_DEBOUNCE_MS);
        let mut queues = self.queues.lock().unwrap();
        let ready_keys: Vec<_> = queues
            .iter()
            .filter(|(k, q)| {
                workspace.is_none_or(|root| root == k.workspace_root)
                    && now.saturating_duration_since(q.first_enqueued_at) >= window
            })
            .map(|(k, _)| k.clone())
            .collect();
        let mut out = Vec::with_capacity(ready_keys.len());
        for k in ready_keys {
            if let Some(q) = queues.remove(&k) {
                out.push((k, q.events.into_iter().collect()));
            }
        }
        out
    }

    /// 停用或重载时立刻清空指定插件在工作区下的所有未投递旧事件。
    pub fn clear_instance(&self, workspace_root: &Path, plugin_id: &str) {
        let mut queues = self.queues.lock().unwrap();
        queues.retain(|k, _| !(k.workspace_root == workspace_root && k.plugin_id == plugin_id));
    }

    pub fn pending_count(&self, workspace_root: &Path, plugin_id: &str) -> usize {
        let queues = self.queues.lock().unwrap();
        queues
            .iter()
            .filter(|(k, _)| k.workspace_root == workspace_root && k.plugin_id == plugin_id)
            .map(|(_, q)| q.events.len())
            .sum()
    }
}

/// 绑定到单个工作区和插件实例的授权受控宿主后端。
pub struct DaemonHostBackend {
    pub workspace_root: PathBuf,
    pub package: PackageRef,
    pub instance: InstanceRef,
    pub user_id: String,
    pub manifest_capabilities: Vec<CapabilityDecl>,
    pub grants: Vec<CapabilityGrant>,
    pub has_write_control: bool,
    pub local_only: bool,
    pub config_json: String,
    pub private_dir: PathBuf,
    pub journal: Arc<AuditJournal>,
    pub ui: Arc<PluginUiHost>,
    live: Option<LiveInstance>,
}

struct LiveInstance {
    token: Arc<AtomicBool>,
    client_id: u64,
    generation: u64,
    control: super::ControlGenFn,
    views: Vec<harnix_plugin::manifest::ViewDecl>,
    store: Option<Arc<Store>>,
    lsp: Option<Arc<crate::lsp::LspManager>>,
    edit_proposals: Option<Arc<super::EditProposalMap>>,
    plugin_root: Option<PathBuf>,
    plugin_home: Option<PathBuf>,
    ui_push: Option<Arc<super::UiPushCoordinator>>,
}

struct LiveWasmEntry {
    context: super::RequestContext,
    has_write_control: bool,
    local_only: bool,
    instance_id: String,
    generation: u64,
    instance: Arc<WasmPluginInstance>,
}

type BreakerMap = BTreeMap<(PathBuf, String), Arc<Mutex<FaultCircuitBreaker>>>;
type AutoAttemptMap = BTreeMap<(PathBuf, String), (String, u64, BTreeSet<String>)>;

/// 托管 L2 WASM 引擎与按 `(workspace, plugin_id)` 隔离的活跃实例表。
#[derive(Default)]
pub struct WasmRuntimeHost {
    engine: Mutex<Option<Arc<WasmEngine>>>,
    instances: Mutex<BTreeMap<(PathBuf, String), LiveWasmEntry>>,
    breakers: Mutex<BreakerMap>,
    auto_attempted: Mutex<AutoAttemptMap>,
    loading: super::RequestLocks<(PathBuf, String)>,
    pub event_batcher: PluginEventBatcher,
}

impl WasmRuntimeHost {
    pub fn new() -> Self {
        Self::default()
    }

    fn engine(&self) -> Result<Arc<WasmEngine>, PluginError> {
        let mut guard = self.engine.lock().unwrap();
        if let Some(eng) = guard.as_ref() {
            return Ok(Arc::clone(eng));
        }
        let eng = Arc::new(
            WasmEngine::new().map_err(|e| PluginError::new("WASM_ENGINE_ERROR", e.to_string()))?,
        );
        *guard = Some(Arc::clone(&eng));
        Ok(eng)
    }

    fn breaker_for(&self, ws: &Path, plugin_id: &str) -> Arc<Mutex<FaultCircuitBreaker>> {
        let mut map = self.breakers.lock().unwrap();
        Arc::clone(
            map.entry((ws.to_path_buf(), plugin_id.to_owned()))
                .or_insert_with(|| Arc::new(Mutex::new(FaultCircuitBreaker::default()))),
        )
    }

    /// 返回 `(loaded, faulted)` 供管理详情页展示。
    pub fn status(&self, ws: &Path, plugin_id: &str) -> (bool, bool) {
        let key = (ws.to_path_buf(), plugin_id.to_owned());
        let loaded = self.instances.lock().unwrap().contains_key(&key);
        let faulted = self
            .breakers
            .lock()
            .unwrap()
            .get(&key)
            .is_some_and(|b| b.lock().unwrap().is_faulted());
        (loaded, faulted)
    }

    pub fn is_instance_loaded(
        &self,
        ws: &Path,
        plugin_id: &str,
        instance_id: &str,
        generation: u64,
    ) -> bool {
        let key = (ws.to_path_buf(), plugin_id.to_owned());
        self.instances.lock().unwrap().get(&key).is_some_and(|e| {
            e.instance_id == instance_id && e.generation == generation && !e.instance.is_faulted()
        })
    }

    pub fn is_faulted(&self, ws: &Path, plugin_id: &str) -> bool {
        let key = (ws.to_path_buf(), plugin_id.to_owned());
        self.breakers
            .lock()
            .unwrap()
            .get(&key)
            .is_some_and(|b| b.lock().unwrap().is_faulted())
    }

    fn already_attempted(
        &self,
        ws: &Path,
        plugin_id: &str,
        inst_id: &str,
        generation: u64,
        event: &str,
    ) -> bool {
        let key = (ws.to_path_buf(), plugin_id.to_owned());
        self.auto_attempted
            .lock()
            .unwrap()
            .get(&key)
            .is_some_and(|(id, g, evs)| id == inst_id && *g == generation && evs.contains(event))
    }

    fn record_attempt(
        &self,
        ws: &Path,
        plugin_id: &str,
        inst_id: &str,
        generation: u64,
        event: &str,
    ) {
        let key = (ws.to_path_buf(), plugin_id.to_owned());
        let mut map = self.auto_attempted.lock().unwrap();
        let entry = map
            .entry(key)
            .or_insert_with(|| (inst_id.to_owned(), generation, BTreeSet::new()));
        if entry.0 != inst_id || entry.1 != generation {
            entry.0 = inst_id.to_owned();
            entry.1 = generation;
            entry.2.clear();
        }
        entry.2.insert(event.to_owned());
    }

    /// 目录变更（停用、切换、热重载、撤销）时驱逐失效实例并清空旧事件队列。
    pub fn sync_catalog(&self, catalog: &super::scope::WorkspaceCatalog) {
        let ws = &catalog.workspace_root;
        let mut stale = Vec::new();
        {
            let mut instances = self.instances.lock().unwrap();
            instances.retain(|(root, pid), entry| {
                if root != ws {
                    return true;
                }
                let keep = catalog.instances.get(pid).is_some_and(|cur| {
                    matches!(
                        cur.state,
                        harnix_plugin::State::Loaded | harnix_plugin::State::Active
                    ) && cur.reference.instance_id == entry.instance_id
                        && cur.reference.generation == entry.generation
                });
                if !keep {
                    stale.push(Arc::clone(&entry.instance));
                }
                keep
            });
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            for instance in stale {
                runtime.spawn(async move {
                    let _ = instance.deactivate().await;
                });
            }
        }
        // 也清空尚未实例化的被停用插件事件与自动激活重试记录
        self.auto_attempted
            .lock()
            .unwrap()
            .retain(|(root, pid), (inst_id, generation, _)| {
                if root != ws {
                    return true;
                }
                catalog.instances.get(pid).is_some_and(|cur| {
                    matches!(
                        cur.state,
                        harnix_plugin::State::Loaded | harnix_plugin::State::Active
                    ) && cur.reference.instance_id == *inst_id
                        && cur.reference.generation == *generation
                })
            });
        let mut queues = self.event_batcher.queues.lock().unwrap();
        queues.retain(|k, _| {
            if &k.workspace_root != ws {
                return true;
            }
            catalog.instances.get(&k.plugin_id).is_some_and(|cur| {
                matches!(
                    cur.state,
                    harnix_plugin::State::Loaded | harnix_plugin::State::Active
                ) && cur.reference.instance_id == k.instance_id
                    && cur.reference.generation == k.generation
            })
        });
    }

    /// 确保目标 WASM 插件实例已加载并激活（若实例已熔断或代次变更则重建）。
    pub async fn ensure_instance(
        &self,
        host: &super::PluginHost,
        ctx: &super::RequestContext,
        plugin_id: &str,
        has_write_control: bool,
        local_only: bool,
    ) -> Result<Arc<WasmPluginInstance>, PluginError> {
        if !host.runtimes().wasm {
            return Err(PluginError::new(
                "RUNTIME_UNAVAILABLE",
                "当前宿主未启用 L2 WASM 运行时",
            ));
        }
        let key = (ctx.workspace_root.clone(), plugin_id.to_owned());
        // 同一插件并发首次调用时只激活一次。等待期间目录和控制权都可能变化。
        let _guard = self.loading.acquire(key.clone()).await;
        host.check_running(&ctx.workspace_root, plugin_id)?;
        let snap = host.checked_wasm_catalog(ctx)?;
        let active = snap.instances.get(plugin_id).ok_or_else(|| {
            PluginError::new(
                "PLUGIN_STALE",
                format!("插件 `{plugin_id}` 未在当前工作区启用"),
            )
        })?;
        let pkg = snap.resources.get(plugin_id).ok_or_else(|| {
            PluginError::new("PLUGIN_STALE", format!("插件 `{plugin_id}` 资源已卸载"))
        })?;
        let Some(wasm_cfg) = pkg
            .package
            .manifest
            .runtime
            .as_ref()
            .and_then(|r| r.wasm.as_ref())
        else {
            return Err(PluginError::new(
                "RUNTIME_UNAVAILABLE",
                format!("插件 `{plugin_id}` 未声明 runtime.wasm"),
            ));
        };

        if let Some(entry) = self.instances.lock().unwrap().get(&key)
            && entry.instance_id == active.reference.instance_id
            && entry.generation == active.reference.generation
            && entry.context == *ctx
            && entry.has_write_control == has_write_control
            && entry.local_only == local_only
            && !entry.instance.is_faulted()
        {
            return Ok(Arc::clone(&entry.instance));
        }

        let norm_entry = harnix_plugin::normalize_rel_path(&wasm_cfg.entry)
            .ok_or_else(|| PluginError::new("INVALID_WASM_ENTRY", "WASM 入口路径非法"))?;
        // 只执行目录核验过的内容。磁盘上的同名文件可能已变更。
        let wasm_bytes = &pkg
            .files
            .iter()
            .find(|f| f.fact.path == norm_entry)
            .ok_or_else(|| {
                PluginError::new(
                    "INVALID_WASM_ENTRY",
                    format!("WASM 入口 `{norm_entry}` 不在已核验文件清单中"),
                )
            })?
            .bytes;

        let mut backend = host.wasm_backend(ctx, plugin_id, has_write_control, local_only)?;
        if let Some(live) = backend.live.as_mut() {
            live.store = Some(Arc::clone(host.store()));
        }
        let engine = self.engine()?;
        let limits = WasmLimits::default()
            .clamp_from_manifest(Some(wasm_cfg.memory_limit_mb), Some(wasm_cfg.timeout_ms));
        let breaker = self.breaker_for(&ctx.workspace_root, plugin_id);
        let inst = Arc::new(
            WasmPluginInstance::load_and_activate_with_breaker(
                &engine,
                wasm_bytes,
                limits,
                Arc::new(backend),
                breaker,
            )
            .await
            .map_err(|e| PluginError::new("WASM_LOAD_FAILED", e.to_string()))?,
        );

        host.checked_wasm_catalog(ctx)?;
        self.instances.lock().unwrap().insert(
            key,
            LiveWasmEntry {
                instance_id: active.reference.instance_id.clone(),
                generation: active.reference.generation,
                context: ctx.clone(),
                has_write_control,
                local_only,
                instance: Arc::clone(&inst),
            },
        );
        Ok(inst)
    }
}

use super::tools::ToolAccess;
impl ToolAccess {
    pub(super) fn wasm(
        catalog: &super::scope::WorkspaceCatalog,
        grants: &super::store::WorkspaceGrantsRecord,
        user: &str,
        id: &str,
    ) -> Option<Self> {
        catalog
            .resources
            .get(id)?
            .package
            .manifest
            .runtime
            .as_ref()?
            .wasm
            .as_ref()?;
        Self::new(catalog, grants, user, id)
    }

    /// 只转发白名单字段。会话结束详情里可能含有路径、命令和错误原文。
    pub(super) fn event_payload(&self, kind: &str, payload: &serde_json::Value) -> Option<String> {
        if !self.allows("events", "subscribe", kind) {
            return None;
        }
        let data = match kind {
            "file_saved" | "diagnostics_updated" => {
                let path = Path::new(payload.get("path")?.as_str()?);
                let path = if path.is_absolute() {
                    path.strip_prefix(&self.0.workspace).ok()?
                } else {
                    path
                };
                let path = harnix_plugin::normalize_rel_path(path.to_str()?)?;
                let allowed = if kind == "file_saved" {
                    self.allows("fs", "read", &path)
                } else {
                    self.allows("lsp", "query", &path)
                };
                if !allowed {
                    return None;
                }
                json!({"path":path})
            }
            "git_head_changed" if self.allows("vcs", "read", "status") => {
                json!({"action":payload.get("action")?.as_str()?})
            }
            "session_started" | "session_ended" => {
                json!({"task_id":payload.get("task_id").and_then(|v| v.as_str()),
                       "session_id":payload.get("session_id").and_then(|v| v.as_str())})
            }
            "tool_used" => {
                json!({"tool":payload.get("tool")?.as_str()?, "is_error":payload.get("is_error")?.as_bool()?})
            }
            _ => return None,
        };
        Some(data.to_string())
    }

    pub(super) fn has_context(&self) -> bool {
        self.0
            .grants
            .iter()
            .filter(|g| g.resource == "agent" && g.action == "context")
            .flat_map(|g| &g.scope)
            .any(|target| self.allows("agent", "context", target))
    }
}

impl super::PluginHost {
    fn require_agent_cap(
        &self,
        ctx: &super::RequestContext,
        id: &str,
        action: &str,
        target: &str,
    ) -> Result<(), PluginError> {
        let snap = self.checked_wasm_catalog(ctx)?;
        let grants = self.store.batch(&ctx.workspace_root)?.grants;
        let access =
            ToolAccess::wasm(&snap, &grants, &ctx.user_id, id).ok_or_else(super::batch::stale)?;
        if !access.allows("agent", action, target) {
            return Err(PluginError::new(
                "CAPABILITY_DENIED",
                format!("插件 {id} 没有对应的 agent.{action} 授权"),
            ));
        }
        Ok(())
    }

    fn checked_wasm_catalog(
        &self,
        ctx: &super::RequestContext,
    ) -> Result<Arc<super::scope::WorkspaceCatalog>, PluginError> {
        let catalog = self.snapshot(&ctx.workspace_root);
        if ctx.catalog_revision != catalog.revision
            || ctx.workspace_root != catalog.workspace_root
            || (self.current_control_gen_fn(ctx.control_generation))(&ctx.workspace_root)
                != ctx.control_generation
        {
            return Err(super::batch::stale());
        }
        Ok(catalog)
    }

    /// 从当前工作区的安装记录和连接取得权限。切换实例后旧回调立即失效。
    pub fn wasm_backend(
        &self,
        ctx: &super::RequestContext,
        id: &str,
        has_write_control: bool,
        local_only: bool,
    ) -> Result<DaemonHostBackend, PluginError> {
        self.check_running(&ctx.workspace_root, id)?;
        let snap = self.checked_wasm_catalog(ctx)?;
        let instance = &snap
            .instances
            .get(id)
            .ok_or_else(super::batch::stale)?
            .reference;
        let pkg = &snap
            .resources
            .get(id)
            .ok_or_else(super::batch::stale)?
            .package;
        if !pkg
            .manifest
            .runtime
            .as_ref()
            .is_some_and(|rt| rt.wasm.is_some())
        {
            return Err(super::batch::stale());
        }
        let batch = self.store.batch(&ctx.workspace_root)?;
        let token = self
            .scopes
            .cancel_token(&ctx.workspace_root, &instance.instance_id)
            .ok_or_else(super::batch::stale)?;
        let mut backend = DaemonHostBackend::new(
            self.store.home(),
            ctx.workspace_root.clone(),
            pkg.package_ref.clone(),
            instance.clone(),
            ctx.user_id.clone(),
            pkg.manifest.capabilities.clone(),
            batch.grants.grants.get(id).cloned().unwrap_or_default(),
            has_write_control,
            local_only,
            batch
                .config
                .get(id)
                .map(ToString::to_string)
                .unwrap_or_else(|| "{}".into()),
            Arc::clone(&self.journal),
            Arc::clone(&self.ui),
        )?;
        backend.live = Some(LiveInstance {
            token,
            client_id: ctx.client_id,
            generation: ctx.control_generation,
            control: self.current_control_gen_fn(ctx.control_generation),
            views: pkg.manifest.contributions.views.clone(),
            store: Some(Arc::clone(&self.store)),
            lsp: self.lsp.read().unwrap().clone(),
            edit_proposals: Some(Arc::clone(&self.edit_proposals)),
            plugin_root: Some(self.store.object_dir(&pkg.package_ref.content_sha256)),
            plugin_home: Some(self.store.home().to_path_buf()),
            ui_push: Some(Arc::clone(&self.ui_push)),
        });
        Ok(backend)
    }

    pub fn wasm_runtime(&self) -> &Arc<WasmRuntimeHost> {
        &self.wasm_runtime
    }

    /// 调用已启用 WASM 插件声明的工具（调用前重查实例、控制权与权限）。
    #[allow(clippy::too_many_arguments)]
    pub async fn invoke_wasm_tool(
        &self,
        ctx: &super::RequestContext,
        plugin_id: &str,
        tool_name: &str,
        args_json: &str,
        call_id: &str,
        has_write_control: bool,
        local_only: bool,
    ) -> Result<ToolOutput, PluginError> {
        let snap = self.snapshot(&ctx.workspace_root);
        let pkg = snap.resources.get(plugin_id).ok_or_else(|| {
            PluginError::new(
                "PLUGIN_STALE",
                format!("插件 `{plugin_id}` 未在当前工作区启用"),
            )
        })?;
        let Some(tool_decl) = pkg
            .package
            .manifest
            .contributions
            .tools
            .iter()
            .find(|t| t.name == tool_name && t.handler == Some(HandlerKind::Wasm))
        else {
            return Err(PluginError::new(
                "NOT_FOUND",
                format!("插件 `{plugin_id}` 未声明 WASM 工具 `{tool_name}`"),
            ));
        };
        self.require_agent_cap(ctx, plugin_id, "tool.register", tool_name)?;
        super::tools::validate_args(pkg, tool_decl, args_json)?;
        if !tool_decl.read_only && !has_write_control {
            return Err(PluginError::new(
                "WORKSPACE_READ_ONLY",
                "当前工作区只读，不能调用可写插件工具",
            ));
        }
        let inst = self
            .wasm_runtime
            .ensure_instance(self, ctx, plugin_id, has_write_control, local_only)
            .await?;
        self.require_agent_cap(ctx, plugin_id, "tool.register", tool_name)?;
        let out = inst
            .invoke_tool(&ToolCall {
                name: tool_name.to_owned(),
                arguments_json: args_json.to_owned(),
                call_id: call_id.to_owned(),
            })
            .await
            .map_err(|e| PluginError::new("WASM_CALL_FAILED", e.to_string()))?;
        self.require_agent_cap(ctx, plugin_id, "tool.register", tool_name)?;
        Ok(out)
    }

    /// 将声明式 UI 动作分发给外部 WASM 插件的 `views.on-ui-action` 导出。
    pub async fn dispatch_wasm_ui_action(
        &self,
        ctx: &super::RequestContext,
        action: &harnix_plugin::ui::UiAction,
        has_write_control: bool,
        local_only: bool,
    ) -> Result<Option<UiViewSnapshot>, PluginError> {
        let pid = &action.identity.plugin_id;
        let inst = self
            .wasm_runtime
            .ensure_instance(self, ctx, pid, has_write_control, local_only)
            .await?;
        let payload = UiActionPayload {
            view_id: action.identity.view_id.clone(),
            revision: action.identity.revision,
            request_id: action.request_id.clone(),
            action_id: action.action_id.clone(),
            form_values: action
                .form_values
                .iter()
                .map(|(k, v)| Kv {
                    key: k.clone(),
                    value: v.clone(),
                })
                .collect(),
            selected_ids: action.selected_ids.clone(),
        };
        inst.on_ui_action(&payload)
            .await
            .map_err(|e| PluginError::new("WASM_UI_ACTION_FAILED", e.to_string()))?;
        self.checked_wasm_catalog(ctx)?;
        Ok(self
            .ui
            .get_shared_snapshot(&ctx.workspace_root, pid, &action.identity.view_id))
    }

    /// 调用 WASM 插件的 `context.resolve-context` 接口。
    pub async fn resolve_wasm_context(
        &self,
        ctx: &super::RequestContext,
        plugin_id: &str,
        query: &str,
        has_write_control: bool,
        local_only: bool,
    ) -> Result<String, PluginError> {
        self.require_agent_cap(ctx, plugin_id, "context", query)?;
        let inst = self
            .wasm_runtime
            .ensure_instance(self, ctx, plugin_id, has_write_control, local_only)
            .await?;
        self.require_agent_cap(ctx, plugin_id, "context", query)?;
        let text = inst
            .resolve_context(query)
            .await
            .map_err(|e| PluginError::new("WASM_CONTEXT_FAILED", e.to_string()))?;
        self.require_agent_cap(ctx, plugin_id, "context", query)?;
        Ok(text)
    }

    /// 只有获得指定事件拦截权的插件才能收到 Hook 内容。
    pub async fn run_wasm_hooks(
        &self,
        ctx: &super::RequestContext,
        event_kind: &str,
        payload_json: &str,
        has_write_control: bool,
        local_only: bool,
    ) -> Result<Vec<HookDecision>, PluginError> {
        if !self.runtimes.wasm {
            return Ok(Vec::new());
        }
        let snap = self.checked_wasm_catalog(ctx)?;
        let mut decisions = Vec::new();
        for (pid, pkg) in &snap.resources {
            if !pkg
                .package
                .manifest
                .capabilities
                .iter()
                .any(|c| c.resource == "hook" && c.action == "intercept")
            {
                continue;
            }
            let allowed = || -> Result<bool, PluginError> {
                let grants = self.store.batch(&ctx.workspace_root)?.grants;
                Ok(ToolAccess::wasm(&snap, &grants, &ctx.user_id, pid)
                    .is_some_and(|a| a.allows("hook", "intercept", event_kind)))
            };
            if !allowed()? {
                continue;
            }
            if !has_write_control {
                return Err(PluginError::new(
                    "WORKSPACE_READ_ONLY",
                    "拦截型 Hook 需要工作区写入权",
                ));
            }
            let inst = self
                .wasm_runtime
                .ensure_instance(self, ctx, pid, has_write_control, local_only)
                .await?;
            if !allowed()? {
                continue;
            }
            match inst
                .on_hook(&HookEvent {
                    kind: event_kind.to_owned(),
                    payload_json: payload_json.to_owned(),
                })
                .await
            {
                Ok(dec) => {
                    if !matches!(dec.decision.as_str(), "allow" | "ask" | "deny" | "block") {
                        return Err(PluginError::new(
                            "HOOK_INVALID_OUTPUT",
                            "插件 Hook 返回了未知决定",
                        ));
                    }
                    self.checked_wasm_catalog(ctx)?;
                    if allowed()? {
                        decisions.push(dec);
                    }
                }
                Err(e) => {
                    return Err(PluginError::new("WASM_HOOK_FAILED", e.to_string()));
                }
            }
        }
        Ok(decisions)
    }

    /// 将达到 150ms 去抖窗口的事件批量投递给仍匹配的活跃 WASM 实例（丢弃过期实例事件）。
    pub async fn flush_plugin_events(
        &self,
        ctx: &super::RequestContext,
        now: Instant,
        has_write_control: bool,
        local_only: bool,
    ) -> Result<usize, PluginError> {
        self.checked_wasm_catalog(ctx)?;
        let ready = self
            .wasm_runtime
            .event_batcher
            .take_ready_for(now, Some(&ctx.workspace_root));
        let mut delivered = 0;
        for (scope, events) in ready {
            delivered += self
                .deliver_events(ctx, scope, events, has_write_control, local_only)
                .await;
        }
        Ok(delivered)
    }

    /// 后台投递没有客户端写控制权。
    pub async fn flush_all_ready_events(&self, now: Instant) -> usize {
        if !self.runtimes.wasm {
            return 0;
        }
        let mut delivered = 0;
        for (scope, events) in self.wasm_runtime.event_batcher.take_ready(now) {
            let ctx = super::RequestContext {
                user_id: super::current_host_user(),
                client_id: 0,
                workspace_root: scope.workspace_root.clone(),
                catalog_revision: self.snapshot(&scope.workspace_root).revision,
                control_generation: self.current_control_gen_fn(0)(&scope.workspace_root),
            };
            delivered += self.deliver_events(&ctx, scope, events, false, true).await;
        }
        delivered
    }

    async fn deliver_events(
        &self,
        ctx: &super::RequestContext,
        scope: EventScopeKey,
        events: Vec<PendingHostEvent>,
        has_write_control: bool,
        local_only: bool,
    ) -> usize {
        let Ok(snap) = self.checked_wasm_catalog(ctx) else {
            return 0;
        };
        let Some(active) = snap.instances.get(&scope.plugin_id) else {
            return 0;
        };
        if active.reference.instance_id != scope.instance_id
            || active.reference.generation != scope.generation
        {
            return 0;
        }
        // 入队后可能已撤权，不能复用当时的授权。
        let Ok(grants) = self.store.batch(&ctx.workspace_root) else {
            return 0;
        };
        let Some(access) = ToolAccess::wasm(&snap, &grants.grants, &ctx.user_id, &scope.plugin_id)
        else {
            return 0;
        };
        let batch: Vec<_> = events
            .into_iter()
            .filter_map(|event| {
                let payload = serde_json::from_str(&event.payload_json).ok()?;
                let payload_json = access.event_payload(&event.kind, &payload)?;
                Some(HostEvent {
                    kind: event.kind,
                    timestamp_ms: event.timestamp_ms,
                    payload_json,
                })
            })
            .collect();
        if batch.is_empty() {
            return 0;
        }
        let Ok(inst) = self
            .wasm_runtime
            .ensure_instance(self, ctx, &scope.plugin_id, has_write_control, local_only)
            .await
        else {
            return 0;
        };
        if self.store.batch(&ctx.workspace_root).is_ok_and(|current| {
            current.grants.grants.get(&scope.plugin_id)
                == grants.grants.grants.get(&scope.plugin_id)
        }) && inst.on_events_batch(&batch).await.is_ok()
        {
            batch.len()
        } else {
            0
        }
    }

    /// 按 `activation_events`（`*`、`onStartupFinished`、`onWorkspaceOpen`、`onWorkspaceContains:<path>`、
    /// `onLanguage:<lang>`、`onCommand:<id>`、`onView:<id>`、`onTool:<name>`）激活匹配的 WASM 插件。
    pub async fn activate_matching_plugins(
        &self,
        ctx: &super::RequestContext,
        event: &str,
        has_write_control: bool,
        local_only: bool,
    ) -> Result<Vec<String>, PluginError> {
        if !self.runtimes.wasm {
            return Ok(Vec::new());
        }
        let snap = self.snapshot(&ctx.workspace_root);
        let targets: Vec<String> = snap
            .resources
            .iter()
            .filter(|(pid, pkg)| {
                snap.instances.get(*pid).is_some_and(|i| {
                    matches!(
                        i.state,
                        harnix_plugin::State::Loaded | harnix_plugin::State::Active
                    )
                }) && pkg
                    .package
                    .manifest
                    .runtime
                    .as_ref()
                    .is_some_and(|r| r.wasm.is_some())
                    && pkg
                        .package
                        .manifest
                        .activation_events
                        .iter()
                        .any(|ev| matches_activation_event(&ctx.workspace_root, ev, event))
            })
            .map(|(pid, _)| pid.clone())
            .collect();
        let mut activated = Vec::new();
        for pid in targets {
            self.wasm_runtime
                .ensure_instance(self, ctx, &pid, has_write_control, local_only)
                .await?;
            activated.push(pid);
        }
        Ok(activated)
    }

    /// 容错的后台自动激活：使用只读上下文，不覆写已有活跃实例，单个插件失败不影响其他插件。
    pub async fn auto_activate_workspace_events(
        &self,
        workspace_root: &Path,
        events: &[String],
    ) -> Vec<String> {
        self.auto_activate_workspace_events_filtered(workspace_root, events, None)
            .await
    }

    pub async fn auto_activate_workspace_events_filtered(
        &self,
        workspace_root: &Path,
        events: &[String],
        plugin_filter: Option<&str>,
    ) -> Vec<String> {
        if !self.runtimes.wasm || events.is_empty() {
            return Vec::new();
        }
        let canon = workspace_root
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.to_path_buf());
        let snap = self.snapshot(&canon);
        let user_id = super::current_host_user();
        let ctx = super::RequestContext {
            user_id: user_id.clone(),
            client_id: 0,
            workspace_root: canon.clone(),
            catalog_revision: snap.revision,
            control_generation: self.current_control_gen_fn(0)(&canon),
        };
        let mut targets = Vec::new();
        for (pid, pkg) in &snap.resources {
            if plugin_filter.is_some_and(|only| pid != only) {
                continue;
            }
            let Some(inst) = snap.instances.get(pid) else {
                continue;
            };
            if !matches!(
                inst.state,
                harnix_plugin::State::Loaded | harnix_plugin::State::Active
            ) {
                continue;
            }
            if pkg
                .package
                .manifest
                .runtime
                .as_ref()
                .is_none_or(|r| r.wasm.is_none())
            {
                continue;
            }
            if self.wasm_runtime.is_instance_loaded(
                &canon,
                pid,
                &inst.reference.instance_id,
                inst.reference.generation,
            ) || self.wasm_runtime.is_faulted(&canon, pid)
            {
                continue;
            }
            let matched = events.iter().find(|trigger| {
                !self.wasm_runtime.already_attempted(
                    &canon,
                    pid,
                    &inst.reference.instance_id,
                    inst.reference.generation,
                    trigger,
                ) && pkg
                    .package
                    .manifest
                    .activation_events
                    .iter()
                    .any(|declared| matches_activation_event(&canon, declared, trigger))
            });
            if let Some(matched_event) = matched {
                targets.push((
                    pid.clone(),
                    inst.reference.instance_id.clone(),
                    inst.reference.generation,
                    matched_event.clone(),
                ));
            }
        }
        let mut activated = Vec::new();
        for (pid, inst_id, generation, matched_event) in targets {
            if self
                .wasm_runtime
                .is_instance_loaded(&canon, &pid, &inst_id, generation)
            {
                continue;
            }
            match self
                .wasm_runtime
                .ensure_instance(self, &ctx, &pid, false, true)
                .await
            {
                Ok(_) => {
                    self.wasm_runtime.record_attempt(
                        &canon,
                        &pid,
                        &inst_id,
                        generation,
                        &matched_event,
                    );
                    let _ = self.journal.record(
                        "wasm_auto_activated",
                        &user_id,
                        &canon,
                        &pid,
                        "ok",
                        json!({ "event": matched_event }),
                    );
                    activated.push(pid);
                }
                Err(err) => {
                    // 目录并发变更导致的瞬时过时不锁死重试，后续事件仍可重新尝试。
                    if err.code != "PLUGIN_STALE" {
                        self.wasm_runtime.record_attempt(
                            &canon,
                            &pid,
                            &inst_id,
                            generation,
                            &matched_event,
                        );
                    }
                    let _ = self.journal.record(
                        "wasm_auto_activated",
                        &user_id,
                        &canon,
                        &pid,
                        "failed",
                        json!({ "event": matched_event, "error": err.code }),
                    );
                }
            }
        }
        activated
    }

    pub async fn activate_for_workspace_open(&self, workspace_root: &Path) -> Vec<String> {
        let events = vec!["onWorkspaceOpen".to_owned(), "onStartupFinished".to_owned()];
        self.auto_activate_workspace_events(workspace_root, &events)
            .await
    }

    pub async fn activate_for_language(
        &self,
        workspace_root: &Path,
        path_or_lang: &str,
    ) -> Vec<String> {
        let Some(event) = language_activation_event(path_or_lang) else {
            return Vec::new();
        };
        self.auto_activate_workspace_events(workspace_root, &[event])
            .await
    }

    pub async fn activate_for_views(
        &self,
        workspace_root: &Path,
        plugin_filter: &str,
        view_filter: &str,
    ) -> Vec<String> {
        if !self.runtimes.wasm {
            return Vec::new();
        }
        let canon = workspace_root
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.to_path_buf());
        let snap = self.snapshot(&canon);
        let mut events = Vec::new();
        for (pid, pkg) in &snap.resources {
            if !plugin_filter.is_empty() && pid != plugin_filter {
                continue;
            }
            if pkg
                .package
                .manifest
                .runtime
                .as_ref()
                .is_none_or(|r| r.wasm.is_none())
            {
                continue;
            }
            for view in &pkg.package.manifest.contributions.views {
                if !view_filter.is_empty() && view.id != view_filter {
                    continue;
                }
                let ev = format!("onView:{}", view.id);
                if !events.contains(&ev) {
                    events.push(ev);
                }
            }
        }
        let only = (!plugin_filter.is_empty()).then_some(plugin_filter);
        self.auto_activate_workspace_events_filtered(&canon, &events, only)
            .await
    }

    pub fn spawn_auto_activate(self: &Arc<Self>, workspace_root: PathBuf, events: Vec<String>) {
        if !self.runtimes.wasm || events.is_empty() {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let host = Arc::clone(self);
            handle.spawn(async move {
                let _ = host
                    .auto_activate_workspace_events(&workspace_root, &events)
                    .await;
            });
        }
    }

    /// 调用已启用 WASM 插件在 `contributions.palette_commands` 中声明的命令。
    #[allow(clippy::too_many_arguments)]
    pub async fn run_wasm_command(
        &self,
        ctx: &super::RequestContext,
        plugin_id: &str,
        command_id: &str,
        args_json: &str,
        has_write_control: bool,
        local_only: bool,
    ) -> Result<String, PluginError> {
        let snap = self.snapshot(&ctx.workspace_root);
        let pkg = snap.resources.get(plugin_id).ok_or_else(|| {
            PluginError::new(
                "PLUGIN_STALE",
                format!("插件 `{plugin_id}` 未在当前工作区启用"),
            )
        })?;
        let declared = pkg
            .package
            .manifest
            .contributions
            .palette_commands
            .iter()
            .any(|c| c.id == command_id && c.handler == Some(HandlerKind::Wasm));
        if !declared {
            return Err(PluginError::new(
                "NOT_FOUND",
                format!("插件 `{plugin_id}` 未声明 WASM 命令 `{command_id}`"),
            ));
        }
        let inst = self
            .wasm_runtime
            .ensure_instance(self, ctx, plugin_id, has_write_control, local_only)
            .await?;
        inst.run_command(command_id, args_json)
            .await
            .map_err(|e| PluginError::new("WASM_COMMAND_FAILED", e.to_string()))
    }
}

/// 校验工作区相对路径是否存在，且路径中每一级都不是符号链接、最终路径不逃逸工作区。
pub fn workspace_contains_safe(workspace_root: &Path, rel_path: &str) -> bool {
    let Some(norm) = harnix_plugin::normalize_rel_path(rel_path) else {
        return false;
    };
    let Ok(canon_root) = workspace_root.canonicalize() else {
        return false;
    };
    let mut cur = canon_root.clone();
    for part in norm.split('/') {
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => return false,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    cur.canonicalize()
        .is_ok_and(|canon| canon.starts_with(&canon_root))
}

/// 根据文件路径扩展名映射到规范语言 ID。
pub fn language_from_path(path: &str) -> Option<&'static str> {
    let ext = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some("rust"),
        "go" => Some("go"),
        "ts" | "tsx" | "mts" | "cts" => Some("typescript"),
        "js" | "jsx" | "mjs" | "cjs" => Some("javascript"),
        "py" | "pyi" => Some("python"),
        "json" => Some("json"),
        "toml" => Some("toml"),
        "md" | "markdown" => Some("markdown"),
        "yaml" | "yml" => Some("yaml"),
        "c" | "h" => Some("c"),
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => Some("cpp"),
        "sh" | "bash" | "zsh" => Some("shell"),
        "sql" => Some("sql"),
        "html" | "htm" => Some("html"),
        "css" => Some("css"),
        _ => None,
    }
}

/// 将文件路径或语言 ID 转换为 `onLanguage:<lang>` 触发事件。
pub fn language_activation_event(path_or_lang: &str) -> Option<String> {
    let trimmed = path_or_lang.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(lang) = language_from_path(trimmed) {
        return Some(format!("onLanguage:{lang}"));
    }
    if !trimmed.contains(['/', '\\', '.'])
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Some(format!("onLanguage:{}", trimmed.to_ascii_lowercase()));
    }
    None
}

/// 判断清单声明的激活事件是否匹配本次宿主触发事件。
pub fn matches_activation_event(workspace_root: &Path, declared: &str, trigger: &str) -> bool {
    if declared == "*" {
        return true;
    }
    if let Some(rel) = declared.strip_prefix("onWorkspaceContains:") {
        if trigger == "onWorkspaceOpen" || trigger == "onStartupFinished" || trigger == declared {
            return workspace_contains_safe(workspace_root, rel);
        }
        return false;
    }
    declared == trigger
}

impl DaemonHostBackend {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        home: &Path,
        workspace_root: PathBuf,
        package: PackageRef,
        instance: InstanceRef,
        user_id: String,
        manifest_capabilities: Vec<CapabilityDecl>,
        grants: Vec<CapabilityGrant>,
        has_write_control: bool,
        local_only: bool,
        config_json: String,
        journal: Arc<AuditJournal>,
        ui: Arc<PluginUiHost>,
    ) -> Result<Self, PluginError> {
        let private_dir = plugin_private_dir(
            home,
            &user_id,
            &workspace_root,
            &package.id,
            &package.source,
        )?;
        Ok(Self {
            workspace_root,
            package,
            instance,
            user_id,
            manifest_capabilities,
            grants,
            has_write_control,
            local_only,
            config_json,
            private_dir,
            journal,
            ui,
            live: None,
        })
    }

    fn current(&self) -> bool {
        self.live.as_ref().is_none_or(|l| {
            !l.token.load(Ordering::Acquire) && (l.control)(&self.workspace_root) == l.generation
        })
    }

    fn check_cap(
        &self,
        resource: &str,
        action_name: &str,
        target: &str,
        requires_write_control: bool,
    ) -> Result<(), String> {
        let grants = if let Some(store) = self.live.as_ref().and_then(|l| l.store.as_ref()) {
            store
                .batch(&self.workspace_root)
                .map(|b| {
                    b.grants
                        .grants
                        .get(&self.package.id)
                        .cloned()
                        .unwrap_or_default()
                })
                .unwrap_or_default()
        } else {
            self.grants.clone()
        };
        let ctx = CallContext {
            user_id: self.user_id.clone(),
            workspace: self.workspace_root.to_string_lossy().into_owned(),
            package: self.package.clone(),
            target_instance: self.instance.clone(),
            active_instance: self.current().then(|| self.instance.clone()),
            has_workspace_access: true,
            has_write_control: self.has_write_control,
            manifest_capabilities: self.manifest_capabilities.clone(),
            grants,
            host_policy_denies: Vec::new(),
            caller_allows: true,
            agent_limits: AgentLimits::default(),
            interactive: false,
        };
        let action = Action {
            resource: resource.to_owned(),
            action: action_name.to_owned(),
            target: target.to_owned(),
            requires_write_control,
            is_text_declaration_only: false,
        };
        let (decision, reason) = decide_with_reason(&ctx, &action);
        match decision {
            Decision::Allow => Ok(()),
            Decision::Deny | Decision::Ask => {
                let _ = self.journal.record(
                    "wasm_capability_denied",
                    &self.user_id,
                    &self.workspace_root,
                    &self.package.id,
                    "denied",
                    json!({
                        "resource": resource,
                        "action": action_name,
                        "target": if resource=="net" {""} else {target},
                        "reason": reason
                    }),
                );
                Err(format!("能力受限：{reason}"))
            }
        }
    }

    fn safe_ws_path(&self, rel: &str) -> Result<PathBuf, String> {
        let rel_path = Path::new(rel);
        if rel_path.is_absolute() {
            return Err("只允许工作区相对路径".into());
        }
        let joined = self.workspace_root.join(rel_path);
        let canon_root = self
            .workspace_root
            .canonicalize()
            .map_err(|e| e.to_string())?;
        let canon = joined
            .canonicalize()
            .map_err(|e| format!("无法解析路径 {rel}: {e}"))?;
        if canon != canon_root.join(rel_path) || !canon.is_file() {
            return Err("只允许读取工作区内的普通文件，不能通过链接改换目标".into());
        }
        Ok(canon)
    }

    fn kv_path(&self) -> PathBuf {
        self.private_dir.join("kv.json")
    }

    fn load_kv(&self) -> Result<BTreeMap<String, String>, String> {
        let path = self.kv_path();
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Ok(meta) if meta.is_file() && meta.len() <= 1024 * 1024 => {}
            _ => return Err("插件存储文件无效或超过 1 MiB".into()),
        }
        let bytes = fs::read(path).map_err(|e| e.to_string())?;
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    }

    fn save_kv(&self, map: &BTreeMap<String, String>) -> Result<(), String> {
        let raw = serde_json::to_vec(map).map_err(|e| e.to_string())?;
        if raw.len() > 1024 * 1024 {
            return Err("插件存储超过 1 MiB".into());
        }
        super::store::atomic_write_file(&self.kv_path(), &raw).map_err(|e| e.to_string())
    }

    fn publish_view(&self, id: &str, raw: &str, modal: bool) -> Result<(), String> {
        let snap = parse_snapshot_json(raw).map_err(|e| e.to_string())?;
        let identity = &snap.identity;
        let slot = match snap.slot {
            UiSlot::ModalForm if modal => "modal_form",
            UiSlot::DrawerTab if !modal => "drawer_tab",
            UiSlot::SidebarSection if !modal => "sidebar_section",
            UiSlot::StatusbarItem if !modal => "statusbar_item",
            UiSlot::AgentToolCard if !modal => "agent_tool_card",
            _ => return Err("视图槽位与操作不匹配".into()),
        };
        let Some(live) = &self.live else {
            return Err("视图未绑定工作区实例".into());
        };
        if identity.workspace_id != self.instance.workspace
            || identity.plugin_id != self.package.id
            || identity.instance_id != self.instance.instance_id
            || identity.generation != self.instance.generation
            || identity.view_id != id
            || identity.client_id != modal.then_some(live.client_id)
            || !live.views.iter().any(|v| {
                v.slot == slot && v.id == id && v.handler == Some(harnix_plugin::HandlerKind::Wasm)
            })
        {
            return Err("视图不属于当前实例或未在清单中声明".into());
        }
        self.check_cap(
            "ui",
            if snap.slot == UiSlot::StatusbarItem {
                "statusbar"
            } else {
                "panel"
            },
            &format!("{slot}:{id}"),
            false,
        )?;
        self.ui
            .register_view(&self.workspace_root, snap)
            .map_err(|e| e.to_string())?;
        if let Some(coord) = live.ui_push.as_ref() {
            coord.notify_view_updated(
                &self.ui,
                &self.workspace_root,
                &self.package.id,
                id,
                Instant::now(),
            );
        }
        Ok(())
    }
}

fn is_loopback_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    matches!(
        parsed.host_str(),
        Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
    )
}

fn is_forbidden_ssrf_ip(ip: std::net::IpAddr, allow_loopback: bool) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            if v4.is_loopback() {
                return !allow_loopback;
            }
            let o = v4.octets();
            v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || v4.is_multicast()
                || (o[0] == 100 && (64..=127).contains(&o[1]))
        }
        std::net::IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return !allow_loopback;
            }
            let seg = v6.segments();
            v6.is_unspecified()
                || v6.is_multicast()
                || (seg[0] & 0xfe00) == 0xfc00
                || (seg[0] & 0xffc0) == 0xfe80
        }
    }
}

fn build_simple_unified_diff(rel_path: &str, old: &str, new: &str) -> String {
    let mut out = format!("--- a/{rel_path}\n+++ b/{rel_path}\n");
    out.push_str(&format!(
        "@@ -1,{} +1,{} @@\n",
        old.lines().count(),
        new.lines().count()
    ));
    for (prefix, text) in [('-', old), ('+', new)] {
        for line in text.split_inclusive('\n') {
            out.push(prefix);
            out.push_str(line);
            if !line.ends_with('\n') {
                out.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
    out
}

impl HostBackend for DaemonHostBackend {
    fn workspace_root_name(&self) -> BoxFuture<'_, String> {
        let name = self
            .workspace_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Box::pin(async move { name })
    }

    fn read_files_batch(
        &self,
        paths: Vec<String>,
        max_bytes_each: u32,
    ) -> BoxFuture<'_, Result<Vec<FileSlice>, String>> {
        Box::pin(async move {
            let cap = (max_bytes_each as usize).clamp(1, 256 * 1024);
            let limits = WasmLimits::default();
            if paths.len() > limits.max_batch_items {
                return Err("文件数量超过批次上限".into());
            }
            let mut remaining = limits.max_response_bytes;
            let mut out = Vec::with_capacity(paths.len());
            for rel in paths {
                self.check_cap("fs", "read", &rel, false)?;
                let target = self.safe_ws_path(&rel)?;
                let mut bytes = Vec::new();
                fs::File::open(target)
                    .and_then(|file| file.take(cap as u64).read_to_end(&mut bytes))
                    .map_err(|e| format!("读取失败 {rel}: {e}"))?;
                let content = String::from_utf8_lossy(&bytes).into_owned();
                remaining = remaining.checked_sub(content.len()).ok_or("批次内容过大")?;
                let end_line = content.lines().count().max(1) as u32;
                out.push(FileSlice {
                    path: rel,
                    start_line: 1,
                    end_line,
                    content,
                });
            }
            Ok(out)
        })
    }

    fn propose_edit(
        &self,
        path: String,
        new_content: String,
        summary: String,
    ) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            self.check_cap("fs", "write", &path, true)?;
            let norm = harnix_plugin::normalize_rel_path(&path)
                .ok_or_else(|| "提议修改路径非法，只允许工作区相对路径".to_string())?;
            if new_content.len() > super::edits::MAX_BYTES || summary.len() > 4096 {
                return Err("提议内容超过 256 KiB 或摘要超过 4 KiB".into());
            }
            let live = self.live.as_ref().ok_or("当前宿主不支持修改审批")?;
            let store = live.edit_proposals.as_ref().ok_or("审批队列不可用")?;
            let original =
                super::edits::read_original(&self.workspace_root, &norm).map_err(|e| e.message)?;
            let old = original.as_deref().unwrap_or_default();
            let diff = build_simple_unified_diff(&norm, old, &new_content);
            // 只有写授权的插件不能从差异反推出原文。
            let response_diff = if self.check_cap("fs", "read", &norm, false).is_ok() {
                diff.clone()
            } else {
                build_simple_unified_diff(&norm, "", &new_content)
            };
            let mut rand = [0u8; 16];
            getrandom::fill(&mut rand).map_err(|e| e.to_string())?;
            let proposal_id = format!("edit-{}", super::journal::sha256_hex(&rand));
            let digest = super::journal::sha256_hex(
                json!([
                    proposal_id,
                    self.instance.instance_id,
                    self.instance.generation,
                    live.generation,
                    self.package.content_sha256,
                    norm,
                    original,
                    new_content,
                    summary
                ])
                .to_string()
                .as_bytes(),
            );
            {
                let mut map = store.lock().unwrap();
                if !self.current() {
                    return Err("插件实例或控制权已变化".into());
                }
                map.retain(|_, p| {
                    p.workspace_root != self.workspace_root
                        || p.control_generation == live.generation
                });
                if map
                    .values()
                    .filter(|p| p.workspace_root == self.workspace_root)
                    .count()
                    >= 64
                {
                    return Err("待审批修改提议已达上限（64 条）".into());
                }
                map.insert(
                    proposal_id.clone(),
                    super::PluginEditProposal {
                        proposal_id: proposal_id.clone(),
                        workspace_root: self.workspace_root.clone(),
                        plugin_id: self.package.id.clone(),
                        user_id: self.user_id.clone(),
                        instance: self.instance.clone(),
                        control_generation: live.generation,
                        path: norm.clone(),
                        original,
                        new_content,
                        summary: summary.clone(),
                        diff,
                        digest,
                    },
                );
            }
            if let Some(push) = &live.ui_push {
                push.notify_view_updated(
                    &self.ui,
                    &self.workspace_root,
                    &self.package.id,
                    "*",
                    Instant::now(),
                );
            }
            let _ = self.journal.record(
                "wasm_propose_edit",
                &self.user_id,
                &self.workspace_root,
                &self.package.id,
                "pending_approval",
                json!({
                    "proposal_id": proposal_id,
                    "path": norm,
                    "summary": summary,
                }),
            );
            serde_json::to_string(&json!({
                "proposal_id": proposal_id,
                "status": "pending_approval",
                "path": norm,
                "summary": summary,
                "diff": response_diff,
            }))
            .map_err(|e| e.to_string())
        })
    }

    fn query_git_status(&self) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            self.check_cap("vcs", "read", "status", false)?;
            let req = harnix_protocol::GitStatusReq {
                workspace_root: self.workspace_root.to_string_lossy().into_owned(),
            };
            let resp = crate::git::handle_git_status(&req).await?;
            let entries: Vec<_> = resp
                .entries
                .into_iter()
                .map(|e| {
                    json!({
                        "path": e.path,
                        "staged": e.staged,
                        "unstaged": e.unstaged,
                        "conflicted": e.conflicted,
                    })
                })
                .collect();
            serde_json::to_string(&json!({
                "is_repo": resp.is_repo,
                "branch": resp.branch,
                "ahead": resp.ahead,
                "behind": resp.behind,
                "entries": entries,
            }))
            .map_err(|e| e.to_string())
        })
    }

    fn query_diagnostics_batch(&self, paths: Vec<String>) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let limits = WasmLimits::default();
            if paths.len() > limits.max_batch_items {
                return Err("诊断查询数量超过批次上限".into());
            }
            for p in &paths {
                self.check_cap("lsp", "query", p, false)?;
            }
            let Some(lsp) = self.live.as_ref().and_then(|l| l.lsp.clone()) else {
                return serde_json::to_string(&json!({ "items": [] })).map_err(|e| e.to_string());
            };
            let ws_str = self.workspace_root.to_string_lossy().into_owned();
            let mut items = Vec::with_capacity(paths.len());
            for p in paths {
                let lang = match Path::new(&p)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                {
                    "rs" => "rust",
                    "go" => "go",
                    "ts" | "tsx" => "typescript",
                    "js" | "jsx" => "javascript",
                    "py" => "python",
                    _ => {
                        items.push(json!({ "path": p, "diagnostics": [] }));
                        continue;
                    }
                };
                let req = harnix_protocol::LspQueryReq {
                    workspace_root: ws_str.clone(),
                    language: lang.into(),
                    kind: "diagnostics".into(),
                    file_path: p.clone(),
                    line: 0,
                    col_utf16: 0,
                    query: String::new(),
                };
                let diags = match lsp.query(&req).await {
                    Ok(resp) => resp
                        .diagnostics
                        .into_iter()
                        .map(|d| {
                            json!({
                                "line": d.line,
                                "col_utf16": d.col_utf16,
                                "severity": d.severity,
                                "message": d.message,
                                "source": d.source,
                            })
                        })
                        .collect::<Vec<_>>(),
                    Err(_) => Vec::new(),
                };
                items.push(json!({ "path": p, "diagnostics": diags }));
            }
            serde_json::to_string(&json!({ "items": items })).map_err(|e| e.to_string())
        })
    }

    fn run_allowed_command(
        &self,
        program: String,
        args: Vec<String>,
        cwd: Option<String>,
    ) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            self.check_cap("proc", "exec", &program, true)?;
            if !harnix_plugin::capability::allows_command(
                &self.manifest_capabilities,
                &program,
                &args,
            ) {
                return Err("命令参数不在插件声明允许列表中".into());
            }
            if program.trim().is_empty() || program.contains('\0') || program.contains("..") {
                return Err("命令程序名非法".into());
            }
            if cwd.as_deref().is_some_and(|s| !s.is_empty()) {
                return Err("沙箱命令仅允许在插件私有目录运行，不支持切换工作目录".into());
            }
            let Some(live) = self.live.as_ref() else {
                return Err("未绑定工作区实例".into());
            };
            let (Some(plugin_root), Some(plugin_home)) = (&live.plugin_root, &live.plugin_home)
            else {
                return Err("缺少插件沙箱目录信息".into());
            };
            let mut policy = super::sandbox::PluginSandboxPolicy::for_plugin(
                plugin_root.clone(),
                self.private_dir.clone(),
                &self.workspace_root,
                plugin_home,
            );
            policy.allow_network = false;
            policy.allow_subprocess = false;
            policy.timeout = Duration::from_secs(5);
            let prog = program.clone();
            let args_owned = args.clone();
            let token = Arc::clone(&live.token);
            let out = tokio::task::spawn_blocking(move || {
                super::sandbox::PluginSandbox::run(&policy, &prog, &args_owned, &[], Some(&token))
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
            let _ = self.journal.record(
                "wasm_run_command",
                &self.user_id,
                &self.workspace_root,
                &self.package.id,
                if out.exit_code == Some(0) {
                    "ok"
                } else {
                    "failed"
                },
                json!({
                    "program": program,
                    "exit_code": out.exit_code,
                    "timed_out": out.timed_out,
                }),
            );
            serde_json::to_string(&json!({
                "exit_code": out.exit_code,
                "stdout": out.stdout,
                "stderr": out.stderr,
                "timed_out": out.timed_out,
            }))
            .map_err(|e| e.to_string())
        })
    }

    fn http_fetch(
        &self,
        method: String,
        url: String,
        headers: Vec<(String, String)>,
        body: Option<Vec<u8>>,
    ) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
        Box::pin(async move {
            let parsed_method = reqwest::Method::from_bytes(method.trim().as_bytes())
                .map_err(|_| "HTTP 方法无效".to_string())?;
            let max_body = WasmLimits::default().max_response_bytes;
            let mut cur_url = url;
            let mut cur_method = parsed_method;
            let mut cur_body = body;
            let mut cur_headers = headers;
            let mut initial_origin: Option<(String, String, u16)> = None;
            for hop in 0..=5u8 {
                let parsed = url::Url::parse(&cur_url).map_err(|_| "地址无效".to_string())?;
                if !matches!(parsed.scheme(), "http" | "https") {
                    return Err("只允许 http/https 协议".into());
                }
                if !parsed.username().is_empty() || parsed.password().is_some() {
                    return Err("禁止在 HTTP URL 中携带凭据".into());
                }
                let host = parsed
                    .host_str()
                    .ok_or_else(|| "缺少主机名".to_string())?
                    .to_string();
                let port = parsed.port_or_known_default().unwrap_or(80);
                let this_origin = (parsed.scheme().to_string(), host.to_ascii_lowercase(), port);
                if let Some(ref orig) = initial_origin {
                    if *orig != this_origin {
                        cur_headers.retain(|(k, _)| {
                            !k.eq_ignore_ascii_case("authorization")
                                && !k.eq_ignore_ascii_case("proxy-authorization")
                                && !k.eq_ignore_ascii_case("cookie")
                        });
                    }
                } else {
                    initial_origin = Some(this_origin);
                }
                self.check_cap("net", "fetch", &host, true)?;
                let is_loop = is_loopback_url(&cur_url);
                if self.local_only && !is_loop {
                    let _ = self.journal.record(
                        "wasm_egress_blocked",
                        &self.user_id,
                        &self.workspace_root,
                        &self.package.id,
                        "blocked",
                        json!({ "host": host, "reason": "D60 LocalOnly", "hop": hop }),
                    );
                    return Err("D60 LocalOnly 模式下禁止访问非本机网络地址".into());
                }
                let host_for_dns = host.trim_matches(['[', ']']).to_string();
                let addrs: Vec<std::net::SocketAddr> =
                    tokio::net::lookup_host((host_for_dns.as_str(), port))
                        .await
                        .map_err(|e| format!("域名解析失败: {e}"))?
                        .collect();
                if addrs.is_empty() {
                    return Err("域名无解析结果".into());
                }
                for addr in &addrs {
                    if is_forbidden_ssrf_ip(addr.ip(), is_loop) {
                        let _ = self.journal.record(
                            "wasm_egress_blocked",
                            &self.user_id,
                            &self.workspace_root,
                            &self.package.id,
                            "blocked",
                            json!({ "host": host, "ip": addr.ip().to_string(), "reason": "SSRF" }),
                        );
                        return Err(format!("禁止访问受保护网络地址: {}", addr.ip()));
                    }
                }
                // 绑定到已核验 IP 并禁用代理，防止 DNS 重绑定和代理绕过。
                let client = reqwest::Client::builder()
                    .resolve(&host_for_dns, addrs[0])
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_secs(10))
                    .build()
                    .map_err(|e| format!("构造 HTTP 客户端失败: {e}"))?;
                let mut req = client.request(cur_method.clone(), parsed.clone());
                for (k, v) in &cur_headers {
                    if !k.eq_ignore_ascii_case("host") {
                        req = req.header(k.as_str(), v.as_str());
                    }
                }
                if let Some(ref payload) = cur_body {
                    req = req.body(payload.clone());
                }
                let mut resp = req
                    .send()
                    .await
                    .map_err(|e| format!("HTTP 请求失败: {e}"))?;
                let status = resp.status();
                if status.is_redirection() {
                    if hop >= 5 {
                        return Err("HTTP 重定向次数超过上限（5 次）".into());
                    }
                    let loc = resp
                        .headers()
                        .get(reqwest::header::LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .ok_or_else(|| "重定向响应缺少 Location 头".to_string())?;
                    cur_url = parsed
                        .join(loc)
                        .map_err(|_| "重定向地址无效".to_string())?
                        .to_string();
                    if status == reqwest::StatusCode::SEE_OTHER
                        || ((status == reqwest::StatusCode::MOVED_PERMANENTLY
                            || status == reqwest::StatusCode::FOUND)
                            && cur_method == reqwest::Method::POST)
                    {
                        cur_method = reqwest::Method::GET;
                        cur_body = None;
                    }
                    continue;
                }
                if resp.content_length().is_some_and(|n| n as usize > max_body) {
                    return Err("HTTP 响应体超过上限".into());
                }
                let mut bytes = Vec::new();
                while let Some(chunk) = resp
                    .chunk()
                    .await
                    .map_err(|e| format!("读取响应失败: {e}"))?
                {
                    if bytes.len() + chunk.len() > max_body {
                        return Err("HTTP 响应体超过上限".into());
                    }
                    bytes.extend_from_slice(&chunk);
                }
                let _ = self.journal.record(
                    "wasm_http_fetch",
                    &self.user_id,
                    &self.workspace_root,
                    &self.package.id,
                    "ok",
                    json!({
                        "host": host,
                        "status": status.as_u16(),
                        "bytes": bytes.len(),
                        "hops": hop,
                    }),
                );
                return Ok((status.as_u16(), bytes));
            }
            Err("HTTP 重定向超出限制".into())
        })
    }

    fn render_view(&self, view_id: String, tree_json: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { self.publish_view(&view_id, &tree_json, false) })
    }

    fn open_modal(&self, modal_id: String, tree_json: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { self.publish_view(&modal_id, &tree_json, true) })
    }

    fn update_statusbar(
        &self,
        item_id: String,
        text: String,
        _tooltip: Option<String>,
        tone: String,
    ) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let Some(live) = &self.live else {
                return Err("状态栏未绑定工作区实例".into());
            };
            if !live.views.iter().any(|v| {
                v.slot == "statusbar_item"
                    && v.id == item_id
                    && v.handler == Some(HandlerKind::Wasm)
            }) {
                return Err("状态栏项未在清单中声明".into());
            }
            self.check_cap(
                "ui",
                "statusbar",
                &format!("statusbar_item:{item_id}"),
                false,
            )?;
            let prev_rev = self
                .ui
                .get_shared_snapshot(&self.workspace_root, &self.package.id, &item_id)
                .map(|s| s.identity.revision)
                .unwrap_or(0);
            let sem_tone = match tone.as_str() {
                "muted" => SemanticTone::Muted,
                "accent" => SemanticTone::Accent,
                "success" => SemanticTone::Success,
                "warning" => SemanticTone::Warning,
                "danger" => SemanticTone::Danger,
                "mono" => SemanticTone::Mono,
                _ => SemanticTone::Primary,
            };
            let label: String = text.chars().take(16).collect();
            let snap = UiViewSnapshot {
                identity: UiViewIdentity {
                    workspace_id: self.instance.workspace.clone(),
                    plugin_id: self.package.id.clone(),
                    instance_id: self.instance.instance_id.clone(),
                    generation: self.instance.generation,
                    view_id: item_id.clone(),
                    revision: prev_rev.saturating_add(1),
                    client_id: None,
                },
                slot: UiSlot::StatusbarItem,
                title: item_id.clone(),
                degraded: None,
                root: UiNode {
                    key: format!("{item_id}_badge"),
                    visible: true,
                    primitive: UiPrimitive::Badge {
                        label,
                        tone: sem_tone,
                    },
                },
            };
            validate_snapshot(&snap).map_err(|e| e.to_string())?;
            self.ui
                .register_view(&self.workspace_root, snap)
                .map_err(|e| e.to_string())?;
            if let Some(coord) = live.ui_push.as_ref() {
                coord.notify_view_updated(
                    &self.ui,
                    &self.workspace_root,
                    &self.package.id,
                    &item_id,
                    Instant::now(),
                );
            }
            Ok(())
        })
    }

    fn notify(&self, level: String, message: String) -> BoxFuture<'_, ()> {
        let journal = Arc::clone(&self.journal);
        let user = self.user_id.clone();
        let ws = self.workspace_root.clone();
        let pid = self.package.id.clone();
        Box::pin(async move {
            let _ = journal.record(
                "wasm_notify",
                &user,
                &ws,
                &pid,
                "ok",
                json!({ "level": level, "message": message }),
            );
        })
    }

    fn get_config_json(&self) -> BoxFuture<'_, String> {
        Box::pin(async move {
            if self.current() {
                self.config_json.clone()
            } else {
                "{}".into()
            }
        })
    }

    fn kv_get(&self, key: String) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            if self.check_cap("storage", "kv", &key, false).is_err() {
                return None;
            }
            self.load_kv().ok()?.get(&key).cloned()
        })
    }

    fn kv_set(&self, key: String, value: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.check_cap("storage", "kv", &key, true)?;
            let mut map = self.load_kv()?;
            map.insert(key, value);
            self.save_kv(&map)
        })
    }
}

/// 将工作区已启用插件声明的 `contributions.tools` 转为 `ToolSpec` 列表供 `ToolSearch` 懒加载。
pub fn deferred_plugin_tool_specs(store: &Store, workspace_root: &Path) -> Vec<ToolSpec> {
    let Ok(pkgs) = store.recover(workspace_root) else {
        return Vec::new();
    };
    pkgs.iter()
        .flat_map(|pkg| {
            pkg.package
                .manifest
                .contributions
                .tools
                .iter()
                .filter_map(|tool| super::tools::tool_spec(pkg, tool))
        })
        .collect()
}

/// 从字节流加载并激活一个受控 WASM 插件实例。
pub async fn load_wasm_instance(
    engine: &WasmEngine,
    wasm_bytes: &[u8],
    memory_limit_mb: Option<u32>,
    timeout_ms: Option<u64>,
    backend: Arc<DaemonHostBackend>,
) -> Result<WasmPluginInstance, PluginError> {
    let limits = WasmLimits::default().clamp_from_manifest(memory_limit_mb, timeout_ms);
    WasmPluginInstance::load_and_activate(engine, wasm_bytes, limits, backend)
        .await
        .map_err(|e| PluginError::new("WASM_LOAD_FAILED", e.to_string()))
}
