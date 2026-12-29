//! 服务端 L2 WASM 插件集成：授权校验的宿主回调、D60 出口拦截、私有 KV、150ms 事件去抖与 ToolSearch 接入。

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use harnix_agent::provider::ToolSpec;
use harnix_plugin::manifest::CapabilityDecl;
use harnix_plugin::ui::parse_snapshot_json;
use harnix_plugin::{
    Action, AgentLimits, CallContext, CapabilityGrant, Decision, InstanceRef, PackageRef,
    decide_with_reason,
};
use harnix_plugin_sdk::FileSlice;
use harnix_plugin_wasm::host::BoxFuture;
use harnix_plugin_wasm::{HostBackend, WasmEngine, WasmLimits, WasmPluginInstance};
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
        let mut queues = self.queues.lock().unwrap();
        let entry = queues.entry(scope).or_insert_with(|| ScopeQueue {
            first_enqueued_at: now,
            events: VecDeque::new(),
        });
        entry.events.push_back(event);
    }

    /// 取出已到达 150ms 去抖窗口的事件批次。
    pub fn take_ready(&self, now: Instant) -> Vec<(EventScopeKey, Vec<PendingHostEvent>)> {
        let window = Duration::from_millis(EVENT_BATCH_DEBOUNCE_MS);
        let mut queues = self.queues.lock().unwrap();
        let ready_keys: Vec<_> = queues
            .iter()
            .filter(|(_, q)| now.saturating_duration_since(q.first_enqueued_at) >= window)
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
        })
    }

    fn check_cap(
        &self,
        resource: &str,
        action_name: &str,
        target: &str,
        requires_write_control: bool,
    ) -> Result<(), String> {
        let ctx = CallContext {
            user_id: self.user_id.clone(),
            workspace: self.workspace_root.to_string_lossy().into_owned(),
            package: self.package.clone(),
            target_instance: self.instance.clone(),
            active_instance: Some(self.instance.clone()),
            has_workspace_access: true,
            has_write_control: self.has_write_control,
            manifest_capabilities: self.manifest_capabilities.clone(),
            grants: self.grants.clone(),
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
                        "target": target,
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
            .unwrap_or_else(|_| self.workspace_root.clone());
        let canon = joined
            .canonicalize()
            .map_err(|e| format!("无法解析路径 {rel}: {e}"))?;
        if !canon.starts_with(&canon_root) {
            return Err("路径越过工作区边界".into());
        }
        Ok(canon)
    }

    fn kv_path(&self) -> PathBuf {
        self.private_dir.join("kv.json")
    }

    fn load_kv(&self) -> BTreeMap<String, String> {
        fs::read_to_string(self.kv_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save_kv(&self, map: &BTreeMap<String, String>) -> Result<(), String> {
        fs::create_dir_all(&self.private_dir).map_err(|e| e.to_string())?;
        let raw = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
        fs::write(self.kv_path(), raw).map_err(|e| e.to_string())
    }
}

fn is_loopback_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "::1"))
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
            let mut out = Vec::with_capacity(paths.len());
            for rel in paths {
                self.check_cap("fs", "read", &rel, false)?;
                let target = self.safe_ws_path(&rel)?;
                let mut bytes = fs::read(&target).map_err(|e| format!("读取失败 {rel}: {e}"))?;
                if bytes.len() > cap {
                    bytes.truncate(cap);
                }
                let content = String::from_utf8_lossy(&bytes).into_owned();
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
        _new_content: String,
        _summary: String,
    ) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            self.check_cap("fs", "write", &path, true)?;
            Err("WASM 插件提议修改需走审批流".into())
        })
    }

    fn query_git_status(&self) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            self.check_cap("git", "read", "status", false)?;
            Ok("{}".into())
        })
    }

    fn query_diagnostics_batch(&self, paths: Vec<String>) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            for p in &paths {
                self.check_cap("lsp", "read", p, false)?;
            }
            Ok("[]".into())
        })
    }

    fn run_allowed_command(
        &self,
        program: String,
        _args: Vec<String>,
        _cwd: Option<String>,
    ) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            self.check_cap("proc", "exec", &program, true)?;
            Err("请使用受控命令执行器运行外部命令".into())
        })
    }

    fn http_fetch(
        &self,
        _method: String,
        url: String,
        _headers: Vec<(String, String)>,
        _body: Option<Vec<u8>>,
    ) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
        Box::pin(async move {
            self.check_cap("net", "fetch", &url, false)?;
            if self.local_only && !is_loopback_url(&url) {
                let _ = self.journal.record(
                    "wasm_egress_blocked",
                    &self.user_id,
                    &self.workspace_root,
                    &self.package.id,
                    "blocked",
                    json!({ "url": url, "reason": "D60 LocalOnly" }),
                );
                return Err("D60 LocalOnly 模式下禁止访问非本机网络地址".into());
            }
            Err("离线宿主未启用出网 HTTP 请求".into())
        })
    }

    fn render_view(&self, view_id: String, tree_json: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.check_cap("ui", "render", &view_id, false)?;
            let snap = parse_snapshot_json(&tree_json).map_err(|e| e.to_string())?;
            self.ui
                .register_view(&self.workspace_root, snap)
                .map_err(|e| e.to_string())
        })
    }

    fn open_modal(&self, modal_id: String, tree_json: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.check_cap("ui", "render", &modal_id, false)?;
            let snap = parse_snapshot_json(&tree_json).map_err(|e| e.to_string())?;
            self.ui
                .register_view(&self.workspace_root, snap)
                .map_err(|e| e.to_string())
        })
    }

    fn update_statusbar(
        &self,
        item_id: String,
        _text: String,
        _tooltip: Option<String>,
        _tone: String,
    ) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { self.check_cap("ui", "render", &item_id, false) })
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
        let cfg = self.config_json.clone();
        Box::pin(async move { cfg })
    }

    fn kv_get(&self, key: String) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            if self.check_cap("storage", "kv", &key, false).is_err() {
                return None;
            }
            self.load_kv().get(&key).cloned()
        })
    }

    fn kv_set(&self, key: String, value: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.check_cap("storage", "kv", &key, false)?;
            let mut map = self.load_kv();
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
    let mut specs = Vec::new();
    for pkg in pkgs {
        let manifest = &pkg.package.manifest;
        for tool in &manifest.contributions.tools {
            let full_name = format!("{}:{}", manifest.id, tool.name);
            let input_schema = tool
                .input_schema
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            specs.push(ToolSpec {
                name: full_name,
                description: tool.summary.clone(),
                input_schema,
            });
        }
    }
    specs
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
