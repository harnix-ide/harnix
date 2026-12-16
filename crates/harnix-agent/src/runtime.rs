//! 单 Agent 顾问模式运行时：工具调度、沙箱命令、待审补丁队列、授权审批与任务溯源。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify, broadcast, mpsc};

use crate::audit::{AuditVerificationReport, TamperEvidentAuditLog};
use crate::crypto::{load_or_create_key, sha256_hex};
use crate::instructions::{
    InstructionBundle, ensure_inside_workspace, load_project_instructions,
    sanitize_instruction_text,
};
use crate::mcp::{McpManager, McpServerConfig, McpServerSnapshot};
use crate::permissions::{
    ActiveGrant, ApprovalTokenManager, CommandDecision, GrantProfile, GrantStore, PermissionRules,
    detect_human_exec_trigger, evaluate_command, now_unix_ms,
};
use crate::provider::{
    ChatMessage, ChatRequest, ChatRole, ContentBlock, DataEgressMode, DegradationNotice,
    ProviderConfig, ProviderKind, ResilientProvider, StreamDelta, ToolSpec, find_preset,
};
use crate::roles::{ModelBinding, RoleProfile, load_roles, resolve_model_binding};
use crate::sandbox::{
    DegradePolicy, PackageCacheProxy, SandboxBackend, SandboxPolicy, ShadowSnapshot,
    ShadowSnapshotManager, default_sandbox_backend, run_with_degrade_gate,
};

/// Agent 工作模式：`advisor`（只出待审补丁）与 `execute`（普通源码拍快照直改，触发器/脏缓冲降级待审）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    #[default]
    Advisor,
    Execute,
}

impl ExecutionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Advisor => "advisor",
            Self::Execute => "execute",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "advisor" => Some(Self::Advisor),
            "execute" | "exec" => Some(Self::Execute),
            _ => None,
        }
    }
}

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
    pub max_steps: Option<u32>,
    pub implementer_model: Option<String>,
    pub enable_package_proxy: bool,
    pub proxy_offline_only: bool,
}

/// 持久化多轮会话状态（`<state_dir>/sessions/<session_id>.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSession {
    pub session_id: String,
    pub title: String,
    pub workspace_root: String,
    pub mode: ExecutionMode,
    pub role: String,
    pub provider: String,
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub tool_records: Vec<ToolExecutionRecord>,
    pub patch_ids: Vec<String>,
    pub snapshot_ids: Vec<String>,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub status: String,
    pub error: Option<String>,
    pub created_ms: u64,
    pub updated_ms: u64,
}

/// 左侧栏会话列表摘要条目。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSessionSummary {
    pub session_id: String,
    pub title: String,
    pub mode: ExecutionMode,
    pub role: String,
    pub provider: String,
    pub model: String,
    pub status: String,
    pub message_count: usize,
    pub updated_ms: u64,
}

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
    pub max_steps: Option<u32>,
    /// D26 校验与 FR-F17 同模型提醒用（可选传入最近 implementer 所用 provider/model）。
    pub implementer_model: Option<String>,
    pub enable_package_proxy: bool,
    pub proxy_offline_only: bool,
}

/// 静态配置参数（由上层 `HarnixConfig.agent` 映射）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRuntimeConfig {
    pub default_provider: String,
    pub default_model: String,
    pub default_role: String,
    pub base_url: Option<String>,
    pub api_key: String,
    pub egress_mode: DataEgressMode,
    pub role_bindings: BTreeMap<String, String>,
    pub project_model_override: Option<String>,
    pub extra_instruction_files: Vec<String>,
    pub max_grants_per_task: u32,
    pub task_max_steps: u32,
    pub checkpoint_interval: u64,
    pub permission_rules: PermissionRules,
    pub degrade_policy: DegradePolicy,
    pub user_config_dir: Option<PathBuf>,
}

impl Default for AgentRuntimeConfig {
    fn default() -> Self {
        Self {
            default_provider: "ollama".to_string(),
            default_model: "qwen2.5-coder:7b".to_string(),
            default_role: "implementer".to_string(),
            base_url: None,
            api_key: String::new(),
            egress_mode: DataEgressMode::LocalOnly,
            role_bindings: BTreeMap::new(),
            project_model_override: None,
            extra_instruction_files: vec!["CLAUDE.md".to_string(), ".cursorrules".to_string()],
            max_grants_per_task: 5,
            task_max_steps: 16,
            checkpoint_interval: 1000,
            permission_rules: PermissionRules::default(),
            degrade_policy: DegradePolicy::FailClosed,
            user_config_dir: None,
        }
    }
}

/// 顾问模式待审补丁条目（FR-F6/F7/F9）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingPatch {
    pub patch_id: String,
    pub task_id: String,
    pub rel_path: String,
    pub summary: String,
    pub unified_diff: String,
    pub base_sha256: String,
    pub new_content: String,
    pub new_sha256: String,
    pub human_exec_trigger_warning: Option<String>,
    pub approval_token: String,
    pub expires_at_ms: u64,
    pub status: String,
}

/// 待审权限画像申请。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingGrantRequest {
    pub request_id: String,
    pub task_id: String,
    pub profile: GrantProfile,
    pub reason: String,
    pub command_preview: String,
    pub approval_token: String,
    pub expires_at_ms: u64,
    pub status: String,
}

/// 工具调用留痕条目。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolExecutionRecord {
    pub call_id: String,
    pub tool_name: String,
    pub arguments: Value,
    pub output: String,
    pub is_error: bool,
    pub sandbox_backend: Option<String>,
    pub exit_code: Option<i32>,
}

/// 完整任务溯源记录（FR-F27）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskProvenance {
    pub task_id: String,
    pub workspace_root: String,
    pub role: String,
    pub prompt: String,
    pub model_binding: ModelBinding,
    pub egress_mode: DataEgressMode,
    pub loaded_instructions: Vec<String>,
    pub degradations: Vec<DegradationNotice>,
    pub messages: Vec<ChatMessage>,
    pub tool_records: Vec<ToolExecutionRecord>,
    pub patch_ids: Vec<String>,
    pub snapshot_ids: Vec<String>,
    pub assistant_summary: String,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub status: String,
    pub error: Option<String>,
    pub created_ms: u64,
    pub finished_ms: Option<u64>,
}

/// 流式推送到前端的 Agent 事件。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentEvent {
    pub task_id: String,
    pub kind: String,
    pub delta: String,
    pub detail_json: String,
    pub timestamp_ms: u64,
}

/// 工作区实时状态快照。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentStatusSnapshot {
    pub workspace_root: String,
    pub active_task_id: Option<String>,
    pub active_task_status: String,
    pub roles: Vec<RoleProfile>,
    pub pending_patches: Vec<PendingPatch>,
    pub pending_grants: Vec<PendingGrantRequest>,
    pub active_grants: Vec<ActiveGrant>,
    pub snapshots: Vec<ShadowSnapshot>,
    pub audit_head_seq: u64,
    pub audit_head_hash: String,
    pub audit_ok: bool,
}

type CancelSignal = (Arc<AtomicBool>, Arc<Notify>);

/// 异步 future 别名，供外部 LSP 桥接 trait 使用。
pub type BoxFuture<'a, T> = Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// 将工作区隔离 LSP 能力桥接给 Agent 工具（由 `harnixd` 注入）。
pub trait AgentLspBridge: Send + Sync {
    fn query_diagnostics<'a>(
        &'a self,
        workspace_root: &'a Path,
        rel_path: &'a str,
    ) -> BoxFuture<'a, Result<String, String>>;

    fn query_symbols<'a>(
        &'a self,
        workspace_root: &'a Path,
        query: &'a str,
    ) -> BoxFuture<'a, Result<String, String>>;
}

/// 工作区级 Agent 运行时容器。
pub struct AgentRuntime {
    workspace_root: PathBuf,
    workspace_canon: PathBuf,
    state_dir: PathBuf,
    scratch_dir: PathBuf,
    provenance_dir: PathBuf,
    sessions_dir: PathBuf,
    pub config: Mutex<AgentRuntimeConfig>,
    audit: Mutex<TamperEvidentAuditLog>,
    token_mgr: Mutex<ApprovalTokenManager>,
    grants: Mutex<GrantStore>,
    snapshots: ShadowSnapshotManager,
    pending_patches: Mutex<Vec<PendingPatch>>,
    pending_grants: Mutex<Vec<PendingGrantRequest>>,
    cancel_flags: Mutex<HashMap<String, CancelSignal>>,
    active_task_id: Mutex<Option<String>>,
    proxy: Mutex<Option<Arc<PackageCacheProxy>>>,
    mcp: Arc<McpManager>,
    lsp_bridge: Mutex<Option<Arc<dyn AgentLspBridge>>>,
    events_tx: broadcast::Sender<AgentEvent>,
    sandbox_override: Option<Arc<dyn SandboxBackend>>,
}

impl AgentRuntime {
    pub fn open(
        workspace_root: PathBuf,
        state_dir: PathBuf,
        checkpoint_path: PathBuf,
        config: AgentRuntimeConfig,
    ) -> io::Result<Arc<Self>> {
        let workspace_canon = workspace_root
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.clone());
        fs::create_dir_all(&state_dir)?;
        let scratch_dir = state_dir.join("scratch");
        fs::create_dir_all(&scratch_dir)?;
        let provenance_dir = state_dir.join("provenance");
        fs::create_dir_all(&provenance_dir)?;
        let sessions_dir = state_dir.join("sessions");
        fs::create_dir_all(&sessions_dir)?;

        let audit_key_path = state_dir.join("keys").join("audit.key");
        let approval_key_path = state_dir.join("keys").join("approval.key");
        let approval_secret = load_or_create_key(&approval_key_path)?;

        let audit = TamperEvidentAuditLog::open(
            state_dir.join("logs").join("audit.jsonl"),
            checkpoint_path,
            &audit_key_path,
            config.checkpoint_interval,
        )?;
        let snapshots =
            ShadowSnapshotManager::new(workspace_canon.clone(), state_dir.join("shadow"))?;
        let mcp = Arc::new(McpManager::open(
            workspace_canon.clone(),
            state_dir.clone(),
            config.user_config_dir.clone(),
        ));

        let (events_tx, _) = broadcast::channel(512);
        Ok(Arc::new(Self {
            workspace_root,
            workspace_canon,
            state_dir,
            scratch_dir,
            provenance_dir,
            sessions_dir,
            config: Mutex::new(config),
            audit: Mutex::new(audit),
            token_mgr: Mutex::new(ApprovalTokenManager::new(approval_secret)),
            grants: Mutex::new(GrantStore::default()),
            snapshots,
            pending_patches: Mutex::new(Vec::new()),
            pending_grants: Mutex::new(Vec::new()),
            cancel_flags: Mutex::new(HashMap::new()),
            active_task_id: Mutex::new(None),
            proxy: Mutex::new(None),
            mcp,
            lsp_bridge: Mutex::new(None),
            events_tx,
            sandbox_override: None,
        }))
    }

    pub fn with_sandbox_override(mut self, backend: Arc<dyn SandboxBackend>) -> Self {
        self.sandbox_override = Some(backend);
        self
    }

    pub async fn set_lsp_bridge(&self, bridge: Arc<dyn AgentLspBridge>) {
        *self.lsp_bridge.lock().await = Some(bridge);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AgentEvent> {
        self.events_tx.subscribe()
    }

    pub async fn update_config(&self, cfg: AgentRuntimeConfig) {
        *self.config.lock().await = cfg;
    }

    pub async fn seed_package_proxy_cache(
        &self,
        url: &str,
        bytes: &[u8],
        offline_only: bool,
    ) -> io::Result<u16> {
        let proxy = self.ensure_proxy(offline_only).await?;
        proxy.set_offline_only(offline_only);
        proxy.seed_cache_entry(url, bytes)?;
        Ok(proxy.tcp_port())
    }

    pub async fn ensure_proxy(&self, offline_only: bool) -> io::Result<Arc<PackageCacheProxy>> {
        let mut guard = self.proxy.lock().await;
        if let Some(p) = &*guard {
            p.set_offline_only(offline_only);
            return Ok(Arc::clone(p));
        }
        let cache_dir = self.state_dir.join("pkg-cache");
        let uds = Some(self.state_dir.join("proxy.sock"));
        let p = Arc::new(PackageCacheProxy::start(cache_dir, None, uds).await?);
        p.set_offline_only(offline_only);
        *guard = Some(Arc::clone(&p));
        Ok(p)
    }

    pub async fn audit_log_path(&self) -> PathBuf {
        self.audit.lock().await.log_path().to_path_buf()
    }

    pub async fn audit_checkpoint_path(&self) -> PathBuf {
        self.audit.lock().await.checkpoint_path().to_path_buf()
    }

    pub async fn verify_audit(&self) -> AuditVerificationReport {
        self.audit.lock().await.verify()
    }

    pub async fn mcp_list_servers(&self) -> Vec<McpServerSnapshot> {
        self.mcp.list_servers().await
    }

    pub async fn mcp_upsert_server(
        &self,
        cfg: McpServerConfig,
    ) -> Result<McpServerSnapshot, String> {
        let res = self.mcp.upsert_server(cfg).await?;
        let _ = self.audit.lock().await.append(
            "mcp_server_upserted",
            "system",
            json!({
                "name": res.name,
                "scope": res.scope,
                "fingerprint": res.fingerprint,
                "trusted": res.trusted,
                "status": res.status,
            }),
        );
        Ok(res)
    }

    pub async fn mcp_set_trust(
        &self,
        name: &str,
        trusted: bool,
        enabled: bool,
        is_trusted_input: bool,
    ) -> Result<McpServerSnapshot, String> {
        let res = self
            .mcp
            .set_trust_and_enabled(name, trusted, enabled, is_trusted_input)
            .await?;
        let _ = self.audit.lock().await.append(
            "mcp_trust_updated",
            "system",
            json!({
                "name": res.name,
                "trusted": res.trusted,
                "enabled": res.enabled,
                "status": res.status,
                "fingerprint": res.fingerprint,
                "is_trusted_input": is_trusted_input,
            }),
        );
        Ok(res)
    }

    pub async fn mcp_delete_server(&self, scope: &str, name: &str) -> Result<bool, String> {
        let removed = self.mcp.delete_server(scope, name).await?;
        if removed {
            let _ = self.audit.lock().await.append(
                "mcp_server_deleted",
                "system",
                json!({ "name": name, "scope": scope }),
            );
        }
        Ok(removed)
    }

    pub async fn export_audit_jsonl(
        &self,
        confirmed: bool,
        exporter: &str,
        dest_path: &Path,
    ) -> Result<u64, String> {
        let mut audit = self.audit.lock().await;
        let _ = audit.append(
            "audit_export_attempt",
            "system",
            json!({ "confirmed": confirmed, "exporter": exporter, "dest": dest_path.display().to_string() }),
        );
        let res = audit.export_jsonl(confirmed, exporter, dest_path);
        let _ = audit.flush_checkpoint();
        res
    }

    pub async fn status_snapshot(&self) -> AgentStatusSnapshot {
        let active_id = self.active_task_id.lock().await.clone();
        let active_status = if let Some(ref tid) = active_id {
            self.load_provenance(tid)
                .ok()
                .map(|p| p.status)
                .unwrap_or_else(|| "running".to_string())
        } else {
            "idle".to_string()
        };
        let roles = load_roles(&self.workspace_canon);
        let patches = self.pending_patches.lock().await.clone();
        let grants_req = self.pending_grants.lock().await.clone();
        let active_grants = self.grants.lock().await.active.clone();
        let snaps = self.snapshots.list().unwrap_or_default();
        let (head_seq, head_hash, audit_ok) = {
            let guard = self.audit.lock().await;
            let (s, h) = guard.head();
            let rep = guard.verify();
            (s, h.to_string(), rep.ok)
        };
        AgentStatusSnapshot {
            workspace_root: self.workspace_root.display().to_string(),
            active_task_id: active_id,
            active_task_status: active_status,
            roles,
            pending_patches: patches,
            pending_grants: grants_req,
            active_grants,
            snapshots: snaps,
            audit_head_seq: head_seq,
            audit_head_hash: head_hash,
            audit_ok,
        }
    }

    pub fn list_provenance(&self) -> io::Result<Vec<TaskProvenance>> {
        let mut list = Vec::new();
        if !self.provenance_dir.is_dir() {
            return Ok(list);
        }
        for entry in fs::read_dir(&self.provenance_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "json")
                && path.is_file()
                && let Ok(bytes) = fs::read(&path)
                && let Ok(prov) = serde_json::from_slice::<TaskProvenance>(&bytes)
            {
                list.push(prov);
            }
        }
        list.sort_by_key(|a| std::cmp::Reverse(a.created_ms));
        Ok(list)
    }

    pub fn load_provenance(&self, task_id: &str) -> io::Result<TaskProvenance> {
        let safe_id = task_id.replace(['/', '\\', '.'], "_");
        let path = self.provenance_dir.join(format!("{safe_id}.json"));
        let bytes = fs::read(path)?;
        serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    fn save_provenance(&self, prov: &TaskProvenance) -> io::Result<()> {
        let safe_id = prov.task_id.replace(['/', '\\', '.'], "_");
        let path = self.provenance_dir.join(format!("{safe_id}.json"));
        let bytes = serde_json::to_vec_pretty(prov)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &path)
    }

    pub fn save_session(&self, session: &AgentSession) -> io::Result<()> {
        let safe_id = session.session_id.replace(['/', '\\', '.'], "_");
        let path = self.sessions_dir.join(format!("{safe_id}.json"));
        let bytes = serde_json::to_vec_pretty(session)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &path)
    }

    pub fn load_session(&self, session_id: &str) -> io::Result<AgentSession> {
        let safe_id = session_id.replace(['/', '\\', '.'], "_");
        let path = self.sessions_dir.join(format!("{safe_id}.json"));
        let bytes = fs::read(path)?;
        serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    pub fn list_sessions(&self) -> io::Result<Vec<AgentSessionSummary>> {
        let mut out = Vec::new();
        if !self.sessions_dir.is_dir() {
            return Ok(out);
        }
        for entry in fs::read_dir(&self.sessions_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "json")
                && path.is_file()
                && let Ok(bytes) = fs::read(&path)
                && let Ok(sess) = serde_json::from_slice::<AgentSession>(&bytes)
            {
                let msg_count = sess
                    .messages
                    .iter()
                    .filter(|m| m.role != ChatRole::System)
                    .count();
                out.push(AgentSessionSummary {
                    session_id: sess.session_id,
                    title: sess.title,
                    mode: sess.mode,
                    role: sess.role,
                    provider: sess.provider,
                    model: sess.model,
                    status: sess.status,
                    message_count: msg_count,
                    updated_ms: sess.updated_ms,
                });
            }
        }
        out.sort_by_key(|s| std::cmp::Reverse(s.updated_ms));
        Ok(out)
    }

    pub fn delete_session(&self, session_id: &str) -> io::Result<bool> {
        let safe_id = session_id.replace(['/', '\\', '.'], "_");
        let path = self.sessions_dir.join(format!("{safe_id}.json"));
        if path.is_file() {
            fs::remove_file(path)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// 取消正在执行的任务（同步触发阻塞或模型等待中的协程立刻退出）。
    pub async fn cancel_task(&self, task_id: &str) -> bool {
        let entry = self.cancel_flags.lock().await.get(task_id).cloned();
        if let Some((flag, notify)) = entry {
            flag.store(true, Ordering::SeqCst);
            notify.notify_waiters();
            let _ = self.audit.lock().await.append(
                "task_cancelled",
                task_id,
                json!({ "task_id": task_id }),
            );
            let _ = self.audit.lock().await.flush_checkpoint();
            self.emit_event(task_id, "task_cancelled", "任务已取消", &json!({}));
            return true;
        }
        false
    }

    /// 异步启动多轮会话的一轮任务：立即落盘用户消息、派发后台执行并返回 `(session_id, task_id)`。
    pub async fn start_session_turn(
        self: &Arc<Self>,
        req: SessionTurnRequest,
    ) -> Result<(String, String), String> {
        let cfg = self.config.lock().await.clone();
        let now = now_unix_ms();
        let task_id = format!("task-{now}");

        let (mut session, is_new) = match req.session_id.as_deref().map(str::trim) {
            Some(sid) if !sid.is_empty() => match self.load_session(sid) {
                Ok(s) => (s, false),
                Err(_) => (
                    AgentSession {
                        session_id: sid.to_string(),
                        title: derive_session_title(&req.prompt),
                        workspace_root: self.workspace_root.display().to_string(),
                        mode: req.mode,
                        role: req.role.clone(),
                        provider: String::new(),
                        model: String::new(),
                        messages: Vec::new(),
                        tool_records: Vec::new(),
                        patch_ids: Vec::new(),
                        snapshot_ids: Vec::new(),
                        total_input_tokens: 0,
                        total_output_tokens: 0,
                        status: "running".to_string(),
                        error: None,
                        created_ms: now,
                        updated_ms: now,
                    },
                    true,
                ),
            },
            _ => (
                AgentSession {
                    session_id: format!("sess-{now}"),
                    title: derive_session_title(&req.prompt),
                    workspace_root: self.workspace_root.display().to_string(),
                    mode: req.mode,
                    role: req.role.clone(),
                    provider: String::new(),
                    model: String::new(),
                    messages: Vec::new(),
                    tool_records: Vec::new(),
                    patch_ids: Vec::new(),
                    snapshot_ids: Vec::new(),
                    total_input_tokens: 0,
                    total_output_tokens: 0,
                    status: "running".to_string(),
                    error: None,
                    created_ms: now,
                    updated_ms: now,
                },
                true,
            ),
        };

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_notify = Arc::new(Notify::new());
        self.cancel_flags.lock().await.insert(
            task_id.clone(),
            (Arc::clone(&cancel_flag), Arc::clone(&cancel_notify)),
        );
        *self.active_task_id.lock().await = Some(task_id.clone());

        let (expanded_prompt, referenced_paths) =
            expand_at_mentions(&self.workspace_canon, &req.prompt);
        let (sanitized_prompt, _) = sanitize_instruction_text(&expanded_prompt, 96 * 1024);
        let prepared = self.prepare_turn_context(
            &cfg,
            &req.role,
            req.active_file.as_deref(),
            req.provider_override.as_deref(),
            req.model_override.as_deref(),
            req.base_url_override.as_deref(),
            req.api_key_override.as_deref(),
            req.egress_mode_override,
            &req.extra_instruction_files,
            req.implementer_model.as_deref(),
        );

        session.mode = req.mode;
        session.role = prepared.role_profile.name.clone();
        session.provider = prepared.model_binding.provider.clone();
        session.model = prepared.model_binding.model.clone();
        session.status = "running".to_string();
        session.error = None;
        session.updated_ms = now;

        if is_new || session.messages.is_empty() {
            session.messages.push(ChatMessage::text(
                ChatRole::System,
                prepared.system_prompt.clone(),
            ));
        } else if let Some(first) = session.messages.first_mut()
            && first.role == ChatRole::System
        {
            *first = ChatMessage::text(ChatRole::System, prepared.system_prompt.clone());
        }
        session
            .messages
            .push(ChatMessage::text(ChatRole::User, sanitized_prompt.clone()));
        let _ = self.save_session(&session);

        let session_id = session.session_id.clone();
        let ret_session_id = session_id.clone();
        let ret_task_id = task_id.clone();
        let rt = Arc::clone(self);
        let dirty_files = req.dirty_files;
        let max_steps = req.max_steps.unwrap_or(cfg.task_max_steps).max(1);
        let enable_proxy = req.enable_package_proxy;
        let proxy_offline = req.proxy_offline_only;
        let mode = req.mode;

        tokio::spawn(async move {
            let mut prov = TaskProvenance {
                task_id: task_id.clone(),
                workspace_root: rt.workspace_root.display().to_string(),
                role: prepared.role_profile.name.clone(),
                prompt: sanitized_prompt,
                model_binding: prepared.model_binding.clone(),
                egress_mode: prepared.egress_mode,
                loaded_instructions: prepared.loaded_instruction_paths.clone(),
                degradations: Vec::new(),
                messages: session.messages.clone(),
                tool_records: Vec::new(),
                patch_ids: Vec::new(),
                snapshot_ids: Vec::new(),
                assistant_summary: String::new(),
                total_input_tokens: 0,
                total_output_tokens: 0,
                status: "running".to_string(),
                error: None,
                created_ms: now,
                finished_ms: None,
            };

            let res = rt
                .run_turn_core(
                    &task_id,
                    Some(&session_id),
                    mode,
                    &cfg,
                    &prepared,
                    &dirty_files,
                    &referenced_paths,
                    max_steps,
                    enable_proxy,
                    proxy_offline,
                    cancel_flag,
                    cancel_notify,
                    &mut prov,
                    Some(&mut session),
                )
                .await;

            match res {
                Ok(_) => {
                    session.status = prov.status.clone();
                    session.messages = prov.messages.clone();
                    session.updated_ms = now_unix_ms();
                    let _ = rt.save_session(&session);
                }
                Err(err) => {
                    session.status = if err.contains("取消") {
                        "cancelled".to_string()
                    } else {
                        "failed".to_string()
                    };
                    session.error = Some(err);
                    session.messages = prov.messages;
                    session.updated_ms = now_unix_ms();
                    let _ = rt.save_session(&session);
                }
            }
        });

        Ok((ret_session_id, ret_task_id))
    }

    /// 运行完整单 Agent 顾问模式任务（FR-F6/F7/F27/F28）。
    pub async fn run_advisor_task(&self, req: AgentRunRequest) -> Result<TaskProvenance, String> {
        let cfg = self.config.lock().await.clone();
        let created_ms = now_unix_ms();
        let task_id = format!("task-{created_ms}");

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_notify = Arc::new(Notify::new());
        self.cancel_flags.lock().await.insert(
            task_id.clone(),
            (Arc::clone(&cancel_flag), Arc::clone(&cancel_notify)),
        );
        *self.active_task_id.lock().await = Some(task_id.clone());

        let prepared = self.prepare_turn_context(
            &cfg,
            &req.role,
            req.active_file.as_deref(),
            req.provider_override.as_deref(),
            req.model_override.as_deref(),
            req.base_url_override.as_deref(),
            req.api_key_override.as_deref(),
            req.egress_mode_override,
            &req.extra_instruction_files,
            req.implementer_model.as_deref(),
        );
        let (expanded_prompt, referenced_paths) =
            expand_at_mentions(&self.workspace_canon, &req.prompt);
        let (sanitized_prompt, _) = sanitize_instruction_text(&expanded_prompt, 96 * 1024);
        let messages = vec![
            ChatMessage::text(ChatRole::System, prepared.system_prompt.clone()),
            ChatMessage::text(ChatRole::User, sanitized_prompt.clone()),
        ];
        let mut prov = TaskProvenance {
            task_id: task_id.clone(),
            workspace_root: self.workspace_root.display().to_string(),
            role: prepared.role_profile.name.clone(),
            prompt: sanitized_prompt,
            model_binding: prepared.model_binding.clone(),
            egress_mode: prepared.egress_mode,
            loaded_instructions: prepared.loaded_instruction_paths.clone(),
            degradations: Vec::new(),
            messages,
            tool_records: Vec::new(),
            patch_ids: Vec::new(),
            snapshot_ids: Vec::new(),
            assistant_summary: String::new(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            status: "running".to_string(),
            error: None,
            created_ms,
            finished_ms: None,
        };
        let max_steps = req.max_steps.unwrap_or(cfg.task_max_steps).max(1);
        self.run_turn_core(
            &task_id,
            None,
            ExecutionMode::Advisor,
            &cfg,
            &prepared,
            &[],
            &referenced_paths,
            max_steps,
            req.enable_package_proxy,
            req.proxy_offline_only,
            cancel_flag,
            cancel_notify,
            &mut prov,
            None,
        )
        .await?;
        Ok(prov)
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_turn_context(
        &self,
        cfg: &AgentRuntimeConfig,
        req_role: &str,
        active_file: Option<&Path>,
        provider_override: Option<&str>,
        model_override: Option<&str>,
        base_url_override: Option<&str>,
        api_key_override: Option<&str>,
        egress_mode_override: Option<DataEgressMode>,
        extra_instruction_files: &[String],
        implementer_model: Option<&str>,
    ) -> PreparedTurnContext {
        let roles = load_roles(&self.workspace_canon);
        let role_name = if req_role.trim().is_empty() {
            cfg.default_role.clone()
        } else {
            req_role.trim().to_ascii_lowercase()
        };
        let role_profile = roles
            .into_iter()
            .find(|r| r.name == role_name)
            .unwrap_or_else(|| crate::roles::preset_roles().remove(1));

        let model_binding = resolve_model_binding(
            &role_profile.name,
            &cfg.default_provider,
            &cfg.default_model,
            role_profile.default_model.as_deref(),
            &cfg.role_bindings,
            cfg.project_model_override.as_deref(),
            provider_override,
            model_override,
            Vec::new(),
            implementer_model,
        );

        let egress_mode = egress_mode_override.unwrap_or(cfg.egress_mode);
        let api_key = api_key_override
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| cfg.api_key.clone());
        let mut provider_cfg = ProviderConfig::from_preset_or_default(
            &model_binding.provider,
            Some(&model_binding.model),
            base_url_override.or(cfg.base_url.as_deref()),
            api_key,
            egress_mode,
        );
        if find_preset(&model_binding.provider).is_none()
            && model_binding.provider.contains("anthropic")
        {
            provider_cfg.kind = ProviderKind::AnthropicNative;
        }

        let mut extra_files = cfg.extra_instruction_files.clone();
        for f in extra_instruction_files {
            if !extra_files.contains(f) {
                extra_files.push(f.clone());
            }
        }
        let instructions: InstructionBundle =
            load_project_instructions(&self.workspace_canon, active_file, &extra_files);
        let loaded_instruction_paths: Vec<String> = instructions
            .files
            .iter()
            .map(|f| f.rel_path.clone())
            .collect();

        let system_prompt = if instructions.combined_context.is_empty() {
            role_profile.system_prompt.clone()
        } else {
            format!(
                "{}\n\n{}",
                role_profile.system_prompt, instructions.combined_context
            )
        };

        PreparedTurnContext {
            role_profile,
            model_binding,
            egress_mode,
            provider_cfg,
            loaded_instruction_paths,
            system_prompt,
        }
    }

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
        max_steps: u32,
        enable_package_proxy: bool,
        proxy_offline_only: bool,
        cancel_flag: Arc<AtomicBool>,
        cancel_notify: Arc<Notify>,
        prov: &mut TaskProvenance,
        mut session_opt: Option<&mut AgentSession>,
    ) -> Result<(), String> {
        let _ = self.save_provenance(prov);
        self.emit_event(
            task_id,
            "task_started",
            &format!(
                "任务启动 [{} · {} · {}/{}]",
                mode.as_str(),
                prepared.role_profile.name,
                prepared.model_binding.provider,
                prepared.model_binding.model
            ),
            &json!({
                "session_id": session_id.unwrap_or(""),
                "mode": mode.as_str(),
                "role": prepared.role_profile.name,
                "binding": prepared.model_binding,
                "instructions": prepared.loaded_instruction_paths,
                "referenced_paths": referenced_paths,
            }),
        );
        let _ = self.audit.lock().await.append(
            "task_started",
            task_id,
            json!({
                "session_id": session_id.unwrap_or(""),
                "mode": mode.as_str(),
                "role": prepared.role_profile.name,
                "provider": prepared.provider_cfg.id,
                "model": prepared.provider_cfg.model,
                "egress_mode": prepared.egress_mode.as_str(),
                "api_key": prepared.provider_cfg.api_key,
                "instructions": prepared.loaded_instruction_paths,
                "referenced_paths": referenced_paths,
            }),
        );

        let proxy_port = if enable_package_proxy {
            self.ensure_proxy(proxy_offline_only)
                .await
                .ok()
                .map(|p| p.tcp_port())
        } else {
            None
        };

        let mut tools = agent_tool_specs(mode);
        tools.extend(self.mcp.list_active_tool_specs().await);
        let mut resilient = ResilientProvider::new(prepared.provider_cfg.clone());
        let context_char_budget =
            (prepared.provider_cfg.capabilities.context_window as usize).saturating_mul(3);

        for _step in 0..max_steps {
            if cancel_flag.load(Ordering::SeqCst) {
                prov.status = "cancelled".to_string();
                prov.finished_ms = Some(now_unix_ms());
                let _ = self.save_provenance(prov);
                self.cancel_flags.lock().await.remove(task_id);
                return Err("任务已被用户取消".to_string());
            }

            if trim_messages_if_needed(&mut prov.messages, context_char_budget) {
                let _ = self.audit.lock().await.append(
                    "context_trimmed",
                    task_id,
                    json!({ "remaining_messages": prov.messages.len() }),
                );
            }

            let (delta_tx, mut delta_rx) = mpsc::unbounded_channel::<StreamDelta>();
            let chat_req = ChatRequest {
                messages: prov.messages.clone(),
                tools: tools.clone(),
                max_tokens: 4096,
                temperature: Some(0.1),
                stream: true,
            };

            let events_tx = self.events_tx.clone();
            let tid_for_stream = task_id.to_string();
            let sid_for_stream = session_id.unwrap_or("").to_string();
            let forwarder = tokio::spawn(async move {
                while let Some(delta) = delta_rx.recv().await {
                    match delta {
                        StreamDelta::Text(t) => {
                            let _ = events_tx.send(AgentEvent {
                                task_id: tid_for_stream.clone(),
                                kind: "text_delta".to_string(),
                                delta: t,
                                detail_json: json!({ "session_id": sid_for_stream }).to_string(),
                                timestamp_ms: now_unix_ms(),
                            });
                        }
                        StreamDelta::Reasoning(r) => {
                            let _ = events_tx.send(AgentEvent {
                                task_id: tid_for_stream.clone(),
                                kind: "reasoning_delta".to_string(),
                                delta: r,
                                detail_json: json!({ "session_id": sid_for_stream }).to_string(),
                                timestamp_ms: now_unix_ms(),
                            });
                        }
                        StreamDelta::Usage(u) => {
                            let _ = events_tx.send(AgentEvent {
                                task_id: tid_for_stream.clone(),
                                kind: "usage".to_string(),
                                delta: String::new(),
                                detail_json: serde_json::to_string(&u).unwrap_or_default(),
                                timestamp_ms: now_unix_ms(),
                            });
                        }
                        StreamDelta::ToolCall { .. } | StreamDelta::Done => {}
                    }
                }
            });

            let complete_res = tokio::select! {
                _ = cancel_notify.notified() => {
                    Err("任务已被用户取消".to_string())
                }
                res = resilient.complete(&chat_req, Some(delta_tx)) => {
                    res.map_err(|e| e.to_string())
                }
            };
            let _ = forwarder.await;

            let resp = match complete_res {
                Ok(r) => r,
                Err(msg) => {
                    let is_cancel = cancel_flag.load(Ordering::SeqCst) || msg.contains("取消");
                    prov.status = if is_cancel {
                        "cancelled".to_string()
                    } else {
                        "failed".to_string()
                    };
                    prov.error = Some(msg.clone());
                    prov.finished_ms = Some(now_unix_ms());
                    let _ = self.save_provenance(prov);
                    if !is_cancel {
                        let _ = self.audit.lock().await.append(
                            "task_failed",
                            task_id,
                            json!({ "error": msg }),
                        );
                        let _ = self.audit.lock().await.flush_checkpoint();
                        self.emit_event(
                            task_id,
                            "task_failed",
                            &msg,
                            &json!({ "session_id": session_id.unwrap_or("") }),
                        );
                    }
                    self.cancel_flags.lock().await.remove(task_id);
                    return Err(msg);
                }
            };

            prov.total_input_tokens = prov
                .total_input_tokens
                .saturating_add(resp.usage.input_tokens);
            prov.total_output_tokens = prov
                .total_output_tokens
                .saturating_add(resp.usage.output_tokens);
            for d in &resp.degradations {
                if !prov.degradations.contains(d) {
                    prov.degradations.push(d.clone());
                }
            }

            prov.messages.push(ChatMessage {
                role: ChatRole::Assistant,
                content: resp.content.clone(),
            });

            if let Some(sess) = session_opt.as_deref_mut() {
                sess.total_input_tokens = sess
                    .total_input_tokens
                    .saturating_add(resp.usage.input_tokens);
                sess.total_output_tokens = sess
                    .total_output_tokens
                    .saturating_add(resp.usage.output_tokens);
                sess.messages = prov.messages.clone();
                sess.updated_ms = now_unix_ms();
                let _ = self.save_session(sess);
            }

            let calls: Vec<(String, String, Value)> = resp
                .tool_calls()
                .into_iter()
                .map(|(id, name, args)| (id.to_string(), name.to_string(), args.clone()))
                .collect();

            if calls.is_empty() {
                prov.assistant_summary = resp.text_concat();
                prov.status = "completed".to_string();
                prov.finished_ms = Some(now_unix_ms());
                let _ = self.save_provenance(prov);
                let _ = self.audit.lock().await.append(
                    "task_completed",
                    task_id,
                    json!({
                        "session_id": session_id.unwrap_or(""),
                        "mode": mode.as_str(),
                        "input_tokens": prov.total_input_tokens,
                        "output_tokens": prov.total_output_tokens,
                        "patch_count": prov.patch_ids.len(),
                        "snapshot_count": prov.snapshot_ids.len(),
                    }),
                );
                let _ = self.audit.lock().await.flush_checkpoint();
                self.emit_event(
                    task_id,
                    "task_completed",
                    &prov.assistant_summary,
                    &json!({
                        "session_id": session_id.unwrap_or(""),
                        "patch_ids": prov.patch_ids,
                        "snapshot_ids": prov.snapshot_ids,
                        "role": prepared.role_profile.name,
                        "provider": prepared.model_binding.provider,
                        "model": prepared.model_binding.model,
                        "input_tokens": prov.total_input_tokens,
                        "output_tokens": prov.total_output_tokens,
                        "mode": mode.as_str(),
                    }),
                );
                self.cancel_flags.lock().await.remove(task_id);
                return Ok(());
            }

            let mut tool_results = Vec::new();
            for (call_id, tool_name, arguments) in calls {
                let rec = self
                    .execute_agent_tool(
                        task_id,
                        session_id,
                        mode,
                        &call_id,
                        &tool_name,
                        &arguments,
                        cfg,
                        dirty_files,
                        proxy_port,
                        prov,
                    )
                    .await;
                self.emit_event(
                    task_id,
                    "tool_result",
                    &format!(
                        "{} -> {}",
                        rec.tool_name,
                        if rec.is_error { "失败" } else { "完成" }
                    ),
                    &json!({
                        "session_id": session_id.unwrap_or(""),
                        "record": rec,
                    }),
                );
                if let Some(sess) = session_opt.as_deref_mut() {
                    sess.tool_records.push(rec.clone());
                    sess.patch_ids = prov.patch_ids.clone();
                    sess.snapshot_ids = prov.snapshot_ids.clone();
                }
                tool_results.push(ContentBlock::ToolResult {
                    tool_call_id: rec.call_id.clone(),
                    content: rec.output.clone(),
                    is_error: rec.is_error,
                });
                prov.tool_records.push(rec);
            }
            prov.messages.push(ChatMessage {
                role: ChatRole::Tool,
                content: tool_results,
            });
            let _ = self.save_provenance(prov);
            if let Some(sess) = session_opt.as_deref_mut() {
                sess.messages = prov.messages.clone();
                sess.updated_ms = now_unix_ms();
                let _ = self.save_session(sess);
            }
        }

        prov.status = "max_steps_reached".to_string();
        prov.assistant_summary = "已达到单任务最大步数上限，任务已停留在当前状态。".to_string();
        prov.finished_ms = Some(now_unix_ms());
        let _ = self.save_provenance(prov);
        let _ = self.audit.lock().await.flush_checkpoint();
        self.emit_event(
            task_id,
            "task_completed",
            &prov.assistant_summary,
            &json!({ "session_id": session_id.unwrap_or("") }),
        );
        self.cancel_flags.lock().await.remove(task_id);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_agent_tool(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        mode: ExecutionMode,
        call_id: &str,
        tool_name: &str,
        args: &Value,
        cfg: &AgentRuntimeConfig,
        dirty_files: &[String],
        proxy_port: Option<u16>,
        prov: &mut TaskProvenance,
    ) -> ToolExecutionRecord {
        self.emit_event(
            task_id,
            "tool_call",
            &format!("调用工具 {tool_name}"),
            &json!({ "session_id": session_id.unwrap_or(""), "tool": tool_name, "args": args }),
        );

        let rec = match tool_name {
            "fs_list" => {
                let rel = args.get("path").and_then(Value::as_str).unwrap_or(".");
                let max_depth = args
                    .get("max_depth")
                    .and_then(Value::as_u64)
                    .unwrap_or(3)
                    .clamp(1, 8) as usize;
                match self.tool_fs_list(rel, max_depth) {
                    Ok(tree) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: tree,
                        is_error: false,
                        sandbox_backend: None,
                        exit_code: None,
                    },
                    Err(err) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: err,
                        is_error: true,
                        sandbox_backend: None,
                        exit_code: None,
                    },
                }
            }
            "fs_read" => {
                let rel = args.get("path").and_then(Value::as_str).unwrap_or("");
                let start_line = args
                    .get("start_line")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize);
                let end_line = args
                    .get("end_line")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize);
                match self.tool_fs_read_range(rel, start_line, end_line) {
                    Ok(content) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: content,
                        is_error: false,
                        sandbox_backend: None,
                        exit_code: None,
                    },
                    Err(err) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: err,
                        is_error: true,
                        sandbox_backend: None,
                        exit_code: None,
                    },
                }
            }
            "fs_search" => {
                let query = args.get("query").and_then(Value::as_str).unwrap_or("");
                let regex = args.get("regex").and_then(Value::as_bool).unwrap_or(false);
                let glob = args.get("glob").and_then(Value::as_str).unwrap_or("");
                let case_sensitive = args
                    .get("case_sensitive")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let max_results = args
                    .get("max_results")
                    .and_then(Value::as_u64)
                    .unwrap_or(100)
                    .clamp(1, 300) as usize;
                match self
                    .tool_fs_search_advanced(query, regex, glob, case_sensitive, max_results)
                    .await
                {
                    Ok(hits) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: hits,
                        is_error: false,
                        sandbox_backend: None,
                        exit_code: None,
                    },
                    Err(err) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: err,
                        is_error: true,
                        sandbox_backend: None,
                        exit_code: None,
                    },
                }
            }
            "fs_delete" => {
                let rel_path = args.get("path").and_then(Value::as_str).unwrap_or("");
                let summary = args
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or("删除文件");
                match self
                    .tool_fs_delete(
                        task_id,
                        session_id,
                        mode,
                        rel_path,
                        summary,
                        dirty_files,
                        prov,
                    )
                    .await
                {
                    Ok(msg) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: msg,
                        is_error: false,
                        sandbox_backend: None,
                        exit_code: None,
                    },
                    Err(err) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: err,
                        is_error: true,
                        sandbox_backend: None,
                        exit_code: None,
                    },
                }
            }
            "git_status" => match self.tool_git_status().await {
                Ok(out) => ToolExecutionRecord {
                    call_id: call_id.to_string(),
                    tool_name: tool_name.to_string(),
                    arguments: args.clone(),
                    output: out,
                    is_error: false,
                    sandbox_backend: None,
                    exit_code: Some(0),
                },
                Err(err) => ToolExecutionRecord {
                    call_id: call_id.to_string(),
                    tool_name: tool_name.to_string(),
                    arguments: args.clone(),
                    output: err,
                    is_error: true,
                    sandbox_backend: None,
                    exit_code: None,
                },
            },
            "git_diff" => {
                let path = args.get("path").and_then(Value::as_str).unwrap_or("");
                let staged = args.get("staged").and_then(Value::as_bool).unwrap_or(false);
                match self.tool_git_diff(path, staged).await {
                    Ok(out) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: out,
                        is_error: false,
                        sandbox_backend: None,
                        exit_code: Some(0),
                    },
                    Err(err) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: err,
                        is_error: true,
                        sandbox_backend: None,
                        exit_code: None,
                    },
                }
            }
            "git_log" => {
                let limit = args
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(15)
                    .clamp(1, 50) as usize;
                let path = args.get("path").and_then(Value::as_str).unwrap_or("");
                match self.tool_git_log(limit, path).await {
                    Ok(out) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: out,
                        is_error: false,
                        sandbox_backend: None,
                        exit_code: Some(0),
                    },
                    Err(err) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: err,
                        is_error: true,
                        sandbox_backend: None,
                        exit_code: None,
                    },
                }
            }
            "lsp_diagnostics" => {
                let rel = args.get("path").and_then(Value::as_str).unwrap_or("");
                match self.tool_lsp_diagnostics(rel).await {
                    Ok(out) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: out,
                        is_error: false,
                        sandbox_backend: Some("lsp-bridge".to_string()),
                        exit_code: None,
                    },
                    Err(err) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: err,
                        is_error: true,
                        sandbox_backend: Some("lsp-bridge".to_string()),
                        exit_code: None,
                    },
                }
            }
            "lsp_symbols" => {
                let query = args.get("query").and_then(Value::as_str).unwrap_or("");
                match self.tool_lsp_symbols(query).await {
                    Ok(out) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: out,
                        is_error: false,
                        sandbox_backend: Some("lsp-bridge".to_string()),
                        exit_code: None,
                    },
                    Err(err) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: err,
                        is_error: true,
                        sandbox_backend: Some("lsp-bridge".to_string()),
                        exit_code: None,
                    },
                }
            }
            "proc_exec" => {
                let program = args.get("program").and_then(Value::as_str).unwrap_or("");
                let cmd_args: Vec<String> = args
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                self.tool_proc_exec(task_id, call_id, program, &cmd_args, cfg, proxy_port)
                    .await
            }
            "fs_edit" => {
                let rel_path = args.get("path").and_then(Value::as_str).unwrap_or("");
                let old_text = args.get("old_text").and_then(Value::as_str).unwrap_or("");
                let new_text = args.get("new_text").and_then(Value::as_str).unwrap_or("");
                let summary = args
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or("局部精确编辑");
                match self.compute_exact_edit_content(rel_path, old_text, new_text) {
                    Ok(updated_content) => {
                        match self
                            .apply_or_propose_write(
                                task_id,
                                session_id,
                                mode,
                                rel_path,
                                &updated_content,
                                summary,
                                dirty_files,
                                prov,
                            )
                            .await
                        {
                            Ok(msg) => ToolExecutionRecord {
                                call_id: call_id.to_string(),
                                tool_name: tool_name.to_string(),
                                arguments: args.clone(),
                                output: msg,
                                is_error: false,
                                sandbox_backend: None,
                                exit_code: None,
                            },
                            Err(err) => ToolExecutionRecord {
                                call_id: call_id.to_string(),
                                tool_name: tool_name.to_string(),
                                arguments: args.clone(),
                                output: err,
                                is_error: true,
                                sandbox_backend: None,
                                exit_code: None,
                            },
                        }
                    }
                    Err(err) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: err,
                        is_error: true,
                        sandbox_backend: None,
                        exit_code: None,
                    },
                }
            }
            "fs_propose_patch" => {
                let rel_path = args.get("path").and_then(Value::as_str).unwrap_or("");
                let new_content = args
                    .get("new_content")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let summary = args
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or("代码修改");
                match self
                    .apply_or_propose_write(
                        task_id,
                        session_id,
                        mode,
                        rel_path,
                        new_content,
                        summary,
                        dirty_files,
                        prov,
                    )
                    .await
                {
                    Ok(msg) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: msg,
                        is_error: false,
                        sandbox_backend: None,
                        exit_code: None,
                    },
                    Err(err) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: tool_name.to_string(),
                        arguments: args.clone(),
                        output: err,
                        is_error: true,
                        sandbox_backend: None,
                        exit_code: None,
                    },
                }
            }
            name if name.starts_with("mcp__") => {
                let _ = self.audit.lock().await.append(
                    "mcp_tool_call",
                    task_id,
                    json!({
                        "tool_name": name,
                        "arguments": args,
                    }),
                );
                let res = self.mcp.call_namespaced_tool(name, args).await;
                match res {
                    Ok((output, is_error)) => {
                        let _ = self.audit.lock().await.append(
                            "mcp_tool_result",
                            task_id,
                            json!({
                                "tool_name": name,
                                "is_error": is_error,
                                "output_len": output.len(),
                            }),
                        );
                        ToolExecutionRecord {
                            call_id: call_id.to_string(),
                            tool_name: name.to_string(),
                            arguments: args.clone(),
                            output,
                            is_error,
                            sandbox_backend: Some("mcp-stdio".to_string()),
                            exit_code: None,
                        }
                    }
                    Err(err) => {
                        let _ = self.audit.lock().await.append(
                            "mcp_tool_result",
                            task_id,
                            json!({
                                "tool_name": name,
                                "is_error": true,
                                "output_len": err.len(),
                            }),
                        );
                        ToolExecutionRecord {
                            call_id: call_id.to_string(),
                            tool_name: name.to_string(),
                            arguments: args.clone(),
                            output: err,
                            is_error: true,
                            sandbox_backend: Some("mcp-stdio".to_string()),
                            exit_code: None,
                        }
                    }
                }
            }
            other => ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: other.to_string(),
                arguments: args.clone(),
                output: format!("未知工具: {other}"),
                is_error: true,
                sandbox_backend: None,
                exit_code: None,
            },
        };

        let _ = self.audit.lock().await.append(
            "tool_exec",
            task_id,
            json!({
                "tool": rec.tool_name,
                "arguments": rec.arguments,
                "is_error": rec.is_error,
                "exit_code": rec.exit_code,
                "sandbox_backend": rec.sandbox_backend,
            }),
        );
        rec
    }

    fn tool_fs_list(&self, rel_path: &str, max_depth: usize) -> Result<String, String> {
        let trimmed = rel_path.trim();
        let rel = if trimmed.is_empty() { "." } else { trimmed };
        let start = ensure_inside_workspace(&self.workspace_canon, Path::new(rel))
            .ok_or_else(|| format!("权限拒绝：目录 `{rel}` 越出工作区或不存在"))?;
        if !start.is_dir() {
            return Err(format!("`{rel}` 不是目录"));
        }
        let mut items = Vec::new();
        collect_dir_tree(&self.workspace_canon, &start, 0, max_depth, &mut items);
        if items.is_empty() {
            Ok("(空目录)".to_string())
        } else {
            Ok(items.join("\n"))
        }
    }

    fn compute_exact_edit_content(
        &self,
        rel_path: &str,
        old_text: &str,
        new_text: &str,
    ) -> Result<String, String> {
        let rel = rel_path.trim().replace('\\', "/");
        if rel.is_empty() || rel.starts_with('/') || rel.contains("..") {
            return Err(format!("非法相对路径: `{rel}`"));
        }
        if old_text.is_empty() {
            return Err(
                "fs_edit 的 old_text 不能为空（创建新文件请用 fs_propose_patch）".to_string(),
            );
        }
        let target = ensure_inside_workspace(&self.workspace_canon, Path::new(&rel))
            .ok_or_else(|| format!("文件不存在或越界: `{rel}`"))?;
        let current = fs::read_to_string(&target).map_err(|e| format!("读取失败: {e}"))?;
        let match_count = current.match_indices(old_text).count();
        if match_count == 0 {
            return Err(format!(
                "未在 `{rel}` 中找到精确匹配的 old_text，请先 fs_read 确认最新内容"
            ));
        }
        if match_count > 1 {
            return Err(format!(
                "old_text 在 `{rel}` 中出现 {match_count} 次，请补充更多上下文确保唯一匹配"
            ));
        }
        Ok(current.replacen(old_text, new_text, 1))
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_or_propose_write(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        mode: ExecutionMode,
        rel_path: &str,
        new_content: &str,
        summary: &str,
        dirty_files: &[String],
        prov: &mut TaskProvenance,
    ) -> Result<String, String> {
        let rel = rel_path.trim().replace('\\', "/");
        if rel.is_empty() || rel.starts_with('/') || rel.contains("..") {
            return Err(format!("非法相对路径: `{rel}`"));
        }
        let trigger = detect_human_exec_trigger(&rel);
        let is_dirty = dirty_files.iter().any(|d| {
            let dn = d.replace('\\', "/");
            dn == rel || dn.ends_with(&format!("/{rel}"))
        });

        // 顾问模式一律入待审队列；执行模式下若命中人类执行触发器或脏缓冲区，强制降级入待审队列（D16/FR-F7/FR-F9）。
        if mode == ExecutionMode::Advisor || trigger.is_some() || is_dirty {
            let patch = self
                .tool_propose_patch(task_id, &rel, new_content, summary)
                .await?;
            prov.patch_ids.push(patch.patch_id.clone());
            let mut note = serde_json::to_string_pretty(&patch).unwrap_or_default();
            if mode == ExecutionMode::Execute {
                let reason = if let Some(warn) = trigger {
                    format!("命中人类执行触发器（{warn}）")
                } else {
                    "文件存在未保存的编辑器脏修改（FR-F7）".to_string()
                };
                note = format!("执行模式安全降级：因{reason}，已改为生成待审补丁队列。\n{note}");
            }
            return Ok(note);
        }

        let target = self.workspace_canon.join(&rel);
        if let Some(parent) = target.parent()
            && parent.exists()
        {
            let canon_parent = parent.canonicalize().map_err(|e| e.to_string())?;
            if !canon_parent.starts_with(&self.workspace_canon) {
                return Err(format!("安全拦截：目标路径 `{rel}` 试图指向工作区外部"));
            }
        }
        let old_content = if target.is_file() {
            fs::read_to_string(&target).unwrap_or_default()
        } else {
            String::new()
        };
        let unified_diff = build_simple_unified_diff(&rel, &old_content, new_content);

        let snap = self
            .snapshots
            .capture(&format!("auto-exec-{task_id}"))
            .map_err(|e| format!("写前创建外部影子快照失败: {e}"))?;

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建父目录失败: {e}"))?;
        }
        let tmp = target.with_extension("harnix.exec.tmp");
        fs::write(&tmp, new_content.as_bytes()).map_err(|e| format!("写临时文件失败: {e}"))?;
        fs::rename(&tmp, &target).map_err(|e| format!("原子落盘失败: {e}"))?;

        prov.snapshot_ids.push(snap.id.clone());
        let _ = self.audit.lock().await.append(
            "file_edited",
            task_id,
            json!({
                "session_id": session_id.unwrap_or(""),
                "rel_path": rel,
                "snapshot_id": snap.id,
                "summary": summary,
            }),
        );
        let _ = self.audit.lock().await.flush_checkpoint();
        self.emit_event(
            task_id,
            "file_edited",
            &format!("已直接写入 {rel} (回滚快照 {})", snap.id),
            &json!({
                "session_id": session_id.unwrap_or(""),
                "rel_path": rel,
                "snapshot_id": snap.id,
                "unified_diff": unified_diff,
            }),
        );

        Ok(format!(
            "已写入 `{rel}`（已保存写前外部快照 {} 供随时回滚）\n{unified_diff}",
            snap.id
        ))
    }

    fn tool_fs_read_range(
        &self,
        rel_path: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
    ) -> Result<String, String> {
        let trimmed = rel_path.trim().replace('\\', "/");
        if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.contains("..") {
            return Err(format!("非法相对路径: `{trimmed}`"));
        }
        let target = ensure_inside_workspace(&self.workspace_canon, Path::new(&trimmed))
            .ok_or_else(|| format!("权限拒绝：路径 `{trimmed}` 越出当前工作区或不存在"))?;
        if target.is_dir() {
            return Err(format!("`{trimmed}` 是目录，请改用 fs_list 查看"));
        }
        let bytes = fs::read(&target).map_err(|e| format!("读取失败: {e}"))?;
        let text = String::from_utf8_lossy(&bytes);
        Ok(format_numbered_lines(
            &trimmed,
            &text,
            start_line,
            end_line,
            400,
            64 * 1024,
        ))
    }

    async fn tool_fs_search_advanced(
        &self,
        query: &str,
        regex: bool,
        glob: &str,
        case_sensitive: bool,
        max_results: usize,
    ) -> Result<String, String> {
        let q = query.trim();
        if q.is_empty() {
            return Err("检索关键字不能为空".to_string());
        }
        let cap = max_results.clamp(1, 300);

        let mut cmd = tokio::process::Command::new("rg");
        cmd.arg("--no-heading")
            .arg("--line-number")
            .arg("--column")
            .arg("--color=never");
        if !regex {
            cmd.arg("--fixed-strings");
        }
        if !case_sensitive {
            cmd.arg("-i");
        }
        let trimmed_glob = glob.trim();
        if !trimmed_glob.is_empty() {
            cmd.arg("-g").arg(trimmed_glob);
        }
        cmd.arg("--").arg(q).arg(".");
        cmd.current_dir(&self.workspace_canon)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if let Ok(out) = cmd.output().await {
            let code = out.status.code().unwrap_or(-1);
            if code == 1 {
                return Ok("未找到匹配文本".to_string());
            }
            if code == 0 {
                let raw = String::from_utf8_lossy(&out.stdout);
                let lines: Vec<&str> = raw.lines().take(cap).collect();
                if lines.is_empty() {
                    return Ok("未找到匹配文本".to_string());
                }
                let truncated = raw.lines().nth(cap).is_some();
                let mut text = lines.join("\n");
                if truncated {
                    text.push_str(&format!("\n... [已达上限 {cap} 条命中]"));
                }
                if text.len() > 64 * 1024 {
                    text.truncate(text.floor_char_boundary(64 * 1024));
                    text.push_str("\n... [输出已截断至 64KiB]");
                }
                return Ok(text);
            }
        }

        // 回退：无 rg 时使用内置递归检索（支持大小写与简易 glob）
        let mut hits = Vec::new();
        collect_search_hits_filtered(
            &self.workspace_canon,
            &self.workspace_canon,
            q,
            trimmed_glob,
            case_sensitive,
            cap,
            &mut hits,
        );
        if hits.is_empty() {
            Ok("未找到匹配文本".to_string())
        } else {
            Ok(hits.join("\n"))
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn tool_fs_delete(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        mode: ExecutionMode,
        rel_path: &str,
        summary: &str,
        dirty_files: &[String],
        prov: &mut TaskProvenance,
    ) -> Result<String, String> {
        let rel = rel_path.trim().replace('\\', "/");
        if rel.is_empty() || rel.starts_with('/') || rel.contains("..") {
            return Err(format!("非法相对路径: `{rel}`"));
        }
        if rel == ".git" || rel.starts_with(".git/") {
            return Err("安全拒绝：禁止通过 fs_delete 修改 .git 目录".to_string());
        }
        let target = ensure_inside_workspace(&self.workspace_canon, Path::new(&rel))
            .ok_or_else(|| format!("文件不存在或越界: `{rel}`"))?;
        if target.is_dir() {
            return Err(format!("`{rel}` 是目录，fs_delete 仅支持删除单个文件"));
        }

        let trigger = detect_human_exec_trigger(&rel);
        let is_dirty = dirty_files.iter().any(|d| {
            let dn = d.replace('\\', "/");
            dn == rel || dn.ends_with(&format!("/{rel}"))
        });

        if mode == ExecutionMode::Advisor || trigger.is_some() || is_dirty {
            let patch = self
                .tool_propose_patch(task_id, &rel, "", &format!("[删除请求] {summary}"))
                .await?;
            prov.patch_ids.push(patch.patch_id.clone());
            let mut note = serde_json::to_string_pretty(&patch).unwrap_or_default();
            if mode == ExecutionMode::Execute {
                let reason = if let Some(warn) = trigger {
                    format!("命中人类执行触发器（{warn}）")
                } else {
                    "文件存在未保存的编辑器脏修改（FR-F7）".to_string()
                };
                note = format!("执行模式安全降级：因{reason}，已改为生成待审删除提案。\n{note}");
            }
            return Ok(note);
        }

        let snap = self
            .snapshots
            .capture(&format!("auto-delete-{task_id}"))
            .map_err(|e| format!("删前创建外部影子快照失败: {e}"))?;
        fs::remove_file(&target).map_err(|e| format!("删除文件失败: {e}"))?;
        prov.snapshot_ids.push(snap.id.clone());

        let _ = self.audit.lock().await.append(
            "file_deleted",
            task_id,
            json!({
                "session_id": session_id.unwrap_or(""),
                "rel_path": rel,
                "snapshot_id": snap.id,
                "summary": summary,
            }),
        );
        let _ = self.audit.lock().await.flush_checkpoint();
        self.emit_event(
            task_id,
            "file_deleted",
            &format!("已删除 {rel} (回滚快照 {})", snap.id),
            &json!({
                "session_id": session_id.unwrap_or(""),
                "rel_path": rel,
                "snapshot_id": snap.id,
            }),
        );
        Ok(format!(
            "已删除 `{rel}`（已保存删前外部快照 {} 供随时回滚）",
            snap.id
        ))
    }

    async fn run_readonly_git(&self, args: &[&str]) -> Result<String, String> {
        let mut cmd = tokio::process::Command::new("git");
        cmd.arg("--no-optional-locks")
            .args(args)
            .current_dir(&self.workspace_canon)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let out = cmd
            .output()
            .await
            .map_err(|e| format!("启动 git 失败: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(if err.is_empty() {
                format!("git 命令失败 (exit={:?})", out.status.code())
            } else {
                format!("git 命令失败: {err}")
            });
        }
        let mut stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        if stdout.trim().is_empty() {
            return Ok("(无输出)".to_string());
        }
        if stdout.len() > 64 * 1024 {
            stdout.truncate(stdout.floor_char_boundary(64 * 1024));
            stdout.push_str("\n... [输出已截断至 64KiB]");
        }
        Ok(stdout)
    }

    async fn tool_git_status(&self) -> Result<String, String> {
        self.run_readonly_git(&["status", "--porcelain=v1", "-b"])
            .await
    }

    async fn tool_git_diff(&self, path: &str, staged: bool) -> Result<String, String> {
        let mut args = vec!["diff"];
        if staged {
            args.push("--cached");
        }
        let rel = path.trim().replace('\\', "/");
        if !rel.is_empty() {
            if rel.starts_with('/') || rel.contains("..") {
                return Err(format!("非法相对路径: `{rel}`"));
            }
            if ensure_inside_workspace(&self.workspace_canon, Path::new(&rel)).is_none() {
                return Err(format!("路径越界或不存在: `{rel}`"));
            }
            args.push("--");
            args.push(&rel);
            return self.run_readonly_git(&args).await;
        }
        self.run_readonly_git(&args).await
    }

    async fn tool_git_log(&self, limit: usize, path: &str) -> Result<String, String> {
        let limit_flag = format!("-n{}", limit.clamp(1, 50));
        let mut args = vec!["log", &limit_flag, "--oneline", "--decorate"];
        let rel = path.trim().replace('\\', "/");
        if !rel.is_empty() {
            if rel.starts_with('/') || rel.contains("..") {
                return Err(format!("非法相对路径: `{rel}`"));
            }
            if ensure_inside_workspace(&self.workspace_canon, Path::new(&rel)).is_none() {
                return Err(format!("路径越界或不存在: `{rel}`"));
            }
            args.push("--");
            args.push(&rel);
            return self.run_readonly_git(&args).await;
        }
        self.run_readonly_git(&args).await
    }

    async fn tool_lsp_diagnostics(&self, rel_path: &str) -> Result<String, String> {
        let bridge = self.lsp_bridge.lock().await.clone();
        let Some(bridge) = bridge else {
            return Err("当前运行时未挂载 LSP 桥接，请改用 proc_exec 运行编译器检查".to_string());
        };
        bridge
            .query_diagnostics(&self.workspace_canon, rel_path.trim())
            .await
    }

    async fn tool_lsp_symbols(&self, query: &str) -> Result<String, String> {
        let bridge = self.lsp_bridge.lock().await.clone();
        let Some(bridge) = bridge else {
            return Err("当前运行时未挂载 LSP 桥接，请改用 fs_search 检索符号".to_string());
        };
        bridge
            .query_symbols(&self.workspace_canon, query.trim())
            .await
    }

    async fn tool_proc_exec(
        &self,
        task_id: &str,
        call_id: &str,
        program: &str,
        cmd_args: &[String],
        cfg: &AgentRuntimeConfig,
        proxy_port: Option<u16>,
    ) -> ToolExecutionRecord {
        let arg_refs: Vec<&str> = cmd_args.iter().map(String::as_str).collect();
        let ws_str = self.workspace_canon.display().to_string();
        let decision = {
            let mut grants = self.grants.lock().await;
            let req_count = grants.requested_count(task_id);
            let dec = evaluate_command(
                program,
                &arg_refs,
                &ws_str,
                &cfg.permission_rules,
                &grants.active,
                req_count,
                cfg.max_grants_per_task,
                now_unix_ms(),
            );
            if matches!(
                dec,
                CommandDecision::NeedsGrant {
                    budget_exhausted: false,
                    ..
                }
            ) {
                grants.record_request(task_id);
            }
            dec
        };

        match decision {
            CommandDecision::HardDenied {
                matched_layer,
                reason,
            } => ToolExecutionRecord {
                call_id: call_id.to_string(),
                tool_name: "proc_exec".to_string(),
                arguments: json!({ "program": program, "args": cmd_args }),
                output: format!("命令被拒绝 [{matched_layer}]: {reason}"),
                is_error: true,
                sandbox_backend: None,
                exit_code: Some(126),
            },
            CommandDecision::NeedsGrant {
                profile,
                reason,
                budget_exhausted,
            } => {
                if budget_exhausted {
                    return ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: "proc_exec".to_string(),
                        arguments: json!({ "program": program, "args": cmd_args }),
                        output: format!(
                            "已达到单任务授权申请上限（{} 次），无法再申请画像 {}: {reason}",
                            cfg.max_grants_per_task,
                            profile.as_str()
                        ),
                        is_error: true,
                        sandbox_backend: None,
                        exit_code: Some(126),
                    };
                }
                let req_id = format!("grantreq-{}-{}", now_unix_ms(), call_id);
                let cmd_preview = format!("{} {}", program, cmd_args.join(" "));
                let payload = format!("grant|{}|{}|{}", req_id, profile.as_str(), cmd_preview);
                let (token, exp) = self.token_mgr.lock().await.issue(
                    task_id,
                    &req_id,
                    payload.as_bytes(),
                    300_000,
                );
                let pending = PendingGrantRequest {
                    request_id: req_id.clone(),
                    task_id: task_id.to_string(),
                    profile,
                    reason: reason.clone(),
                    command_preview: cmd_preview,
                    approval_token: token,
                    expires_at_ms: exp,
                    status: "pending".to_string(),
                };
                self.pending_grants.lock().await.push(pending.clone());
                self.emit_event(
                    task_id,
                    "grant_requested",
                    &format!("申请授权画像 {}: {reason}", profile.display_title()),
                    &serde_json::to_value(&pending).unwrap_or_default(),
                );
                // FR-F32: 拒后解释 + 下一步可升级授权画像指引
                ToolExecutionRecord {
                    call_id: call_id.to_string(),
                    tool_name: "proc_exec".to_string(),
                    arguments: json!({ "program": program, "args": cmd_args }),
                    output: format!(
                        "命令暂停等待授权 [grant_req_id={req_id}]：{reason}。请在审批面板批准 `{}` 授权画像后重试。",
                        profile.as_str()
                    ),
                    is_error: true,
                    sandbox_backend: None,
                    exit_code: Some(126),
                }
            }
            CommandDecision::AllowDefault { .. } | CommandDecision::AllowByGrant { .. } => {
                let mut policy = SandboxPolicy::default_for_workspace(
                    self.workspace_canon.clone(),
                    self.scratch_dir.clone(),
                );
                policy.proxy_port = proxy_port;
                if let Some(p) = proxy_port {
                    let proxy_url = format!("http://127.0.0.1:{p}");
                    policy
                        .extra_env
                        .push(("HARNIX_PROXY_URL".to_string(), proxy_url.clone()));
                    policy.extra_env.push(("HTTP_PROXY".to_string(), proxy_url));
                    // 为隔离 Cargo 配置一个 scratch 下的 CARGO_HOME 指向只读缓存代理
                    let cargo_home = self.scratch_dir.join("cargo-home");
                    let _ = fs::create_dir_all(&cargo_home);
                    let _ = fs::write(
                        cargo_home.join("config.toml"),
                        format!(
                            "[source.crates-io]\nreplace-with = \"harnix-proxy\"\n\n[source.harnix-proxy]\nregistry = \"sparse+http://127.0.0.1:{p}/index/\"\n"
                        ),
                    );
                    policy.extra_env.push((
                        "CARGO_HOME".to_string(),
                        cargo_home.to_string_lossy().into_owned(),
                    ));
                }

                let backend: Box<dyn SandboxBackend> =
                    if let Some(ref custom) = self.sandbox_override {
                        struct ArcWrap(Arc<dyn SandboxBackend>);
                        impl SandboxBackend for ArcWrap {
                            fn name(&self) -> &'static str {
                                self.0.name()
                            }
                            fn is_available(&self) -> bool {
                                self.0.is_available()
                            }
                            fn run(
                                &self,
                                policy: &SandboxPolicy,
                                cwd: &Path,
                                program: &str,
                                args: &[&str],
                            ) -> Result<crate::sandbox::CommandOutput, crate::sandbox::SandboxError>
                            {
                                self.0.run(policy, cwd, program, args)
                            }
                        }
                        Box::new(ArcWrap(Arc::clone(custom)))
                    } else {
                        default_sandbox_backend()
                    };

                let backend_name = backend.name().to_string();
                let res = run_with_degrade_gate(
                    backend.as_ref(),
                    cfg.degrade_policy,
                    &policy,
                    &self.workspace_canon,
                    program,
                    &arg_refs,
                );

                match res {
                    Ok(out) => {
                        let combined = format!(
                            "exit_code={}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                            out.exit_code, out.stdout, out.stderr
                        );
                        ToolExecutionRecord {
                            call_id: call_id.to_string(),
                            tool_name: "proc_exec".to_string(),
                            arguments: json!({ "program": program, "args": cmd_args }),
                            output: combined,
                            is_error: out.exit_code != 0,
                            sandbox_backend: Some(backend_name),
                            exit_code: Some(out.exit_code),
                        }
                    }
                    Err(err) => ToolExecutionRecord {
                        call_id: call_id.to_string(),
                        tool_name: "proc_exec".to_string(),
                        arguments: json!({ "program": program, "args": cmd_args }),
                        output: format!("沙箱执行失败: {err}"),
                        is_error: true,
                        sandbox_backend: Some(backend_name),
                        exit_code: Some(125),
                    },
                }
            }
        }
    }

    async fn tool_propose_patch(
        &self,
        task_id: &str,
        rel_path: &str,
        new_content: &str,
        summary: &str,
    ) -> Result<PendingPatch, String> {
        let rel = rel_path.trim().replace('\\', "/");
        if rel.is_empty() || rel.starts_with('/') || rel.contains("..") {
            return Err(format!("非法相对路径: `{rel}`"));
        }
        let target = self.workspace_canon.join(&rel);
        // 校验已存在的父路径不会通过符号链接逃逸工作区
        if let Some(parent) = target.parent()
            && parent.exists()
        {
            let canon_parent = parent.canonicalize().map_err(|e| e.to_string())?;
            if !canon_parent.starts_with(&self.workspace_canon) {
                return Err(format!("安全拦截：目标路径 `{rel}` 试图指向工作区外部"));
            }
        }

        let old_content = if target.is_file() {
            fs::read_to_string(&target).unwrap_or_default()
        } else {
            String::new()
        };
        let base_sha256 = sha256_hex(old_content.as_bytes());
        let new_sha256 = sha256_hex(new_content.as_bytes());
        let unified_diff = build_simple_unified_diff(&rel, &old_content, new_content);
        let trigger_warning = detect_human_exec_trigger(&rel).map(ToOwned::to_owned);

        let patch_id = format!(
            "patch-{}-{}",
            now_unix_ms(),
            self.pending_patches.lock().await.len() + 1
        );
        let payload = canonical_patch_payload(task_id, &patch_id, &rel, &base_sha256, &new_sha256);
        let (token, expires_at_ms) = self
            .token_mgr
            .lock()
            .await
            .issue(task_id, &patch_id, &payload, 3_600_000);

        let patch = PendingPatch {
            patch_id: patch_id.clone(),
            task_id: task_id.to_string(),
            rel_path: rel.clone(),
            summary: summary.to_string(),
            unified_diff,
            base_sha256,
            new_content: new_content.to_string(),
            new_sha256,
            human_exec_trigger_warning: trigger_warning.clone(),
            approval_token: token,
            expires_at_ms,
            status: "pending".to_string(),
        };
        self.pending_patches.lock().await.push(patch.clone());

        let _ = self.audit.lock().await.append(
            "patch_proposed",
            task_id,
            json!({
                "patch_id": patch_id,
                "rel_path": rel,
                "human_exec_trigger": trigger_warning,
            }),
        );
        self.emit_event(
            task_id,
            "patch_proposed",
            &format!("待审补丁: {rel}"),
            &serde_json::to_value(&patch).unwrap_or_default(),
        );
        Ok(patch)
    }

    /// 审批并决定是否落地待审补丁（严格验证 `is_trusted_input`、HMAC 令牌、脏缓冲区保护与外部快照）。
    pub async fn decide_patch(
        &self,
        patch_id: &str,
        approved: bool,
        is_trusted_input: bool,
        approval_token: &str,
        dirty_files: &[String],
    ) -> Result<(PendingPatch, Option<ShadowSnapshot>), String> {
        let mut patches = self.pending_patches.lock().await;
        let idx = patches
            .iter()
            .position(|p| p.patch_id == patch_id)
            .ok_or_else(|| format!("未找到待审补丁 `{patch_id}`"))?;
        if patches[idx].status != "pending" {
            return Err(format!(
                "补丁 `{patch_id}` 状态为 {}，不可重复审批",
                patches[idx].status
            ));
        }

        let patch_snapshot = patches[idx].clone();
        let payload = canonical_patch_payload(
            &patch_snapshot.task_id,
            &patch_snapshot.patch_id,
            &patch_snapshot.rel_path,
            &patch_snapshot.base_sha256,
            &patch_snapshot.new_sha256,
        );
        self.token_mgr.lock().await.verify(
            is_trusted_input,
            &patch_snapshot.task_id,
            &patch_snapshot.patch_id,
            &payload,
            approval_token,
        )?;

        if !approved {
            self.token_mgr
                .lock()
                .await
                .consume(&patch_snapshot.task_id, &patch_snapshot.patch_id);
            patches[idx].status = "rejected".to_string();
            let updated = patches[idx].clone();
            drop(patches);
            let _ = self.audit.lock().await.append(
                "patch_rejected",
                &updated.task_id,
                json!({ "patch_id": updated.patch_id, "rel_path": updated.rel_path }),
            );
            let _ = self.audit.lock().await.flush_checkpoint();
            self.emit_event(
                &updated.task_id,
                "patch_rejected",
                &updated.rel_path,
                &json!({}),
            );
            return Ok((updated, None));
        }

        // FR-F7: 脏缓冲区保护（在消耗令牌前检查，保存编辑器后仍可凭原令牌继续审批）。
        let norm_rel = patch_snapshot.rel_path.replace('\\', "/");
        if dirty_files.iter().any(|d| {
            let dn = d.replace('\\', "/");
            dn == norm_rel || dn.ends_with(&format!("/{norm_rel}"))
        }) {
            return Err(format!(
                "安全保护（FR-F7）：文件 `{}` 在编辑器中有未保存的脏修改，请先保存或丢弃本地编辑后再批准落地",
                patch_snapshot.rel_path
            ));
        }

        let target = self.workspace_canon.join(&patch_snapshot.rel_path);
        let cur_content = if target.is_file() {
            fs::read_to_string(&target).unwrap_or_default()
        } else {
            String::new()
        };
        if sha256_hex(cur_content.as_bytes()) != patch_snapshot.base_sha256 {
            return Err(format!(
                "冲突：磁盘文件 `{}` 在补丁生成后已被外部修改，已中止覆盖",
                patch_snapshot.rel_path
            ));
        }

        // 所有前置校验通过，正式消耗审批令牌并生成外部快照 + 原子落盘
        self.token_mgr
            .lock()
            .await
            .consume(&patch_snapshot.task_id, &patch_snapshot.patch_id);

        // 落地前生成外部 `GIT_DIR` 影子快照
        let snap = self
            .snapshots
            .capture(&format!("pre-apply-{}", patch_snapshot.patch_id))
            .map_err(|e| format!("创建外部影子快照失败: {e}"))?;

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建父目录失败: {e}"))?;
        }
        let tmp = target.with_extension("harnix.patch.tmp");
        fs::write(&tmp, patch_snapshot.new_content.as_bytes())
            .map_err(|e| format!("写入临时文件失败: {e}"))?;
        fs::rename(&tmp, &target).map_err(|e| format!("原子落盘失败: {e}"))?;

        patches[idx].status = "applied".to_string();
        let updated = patches[idx].clone();
        drop(patches);

        if let Ok(mut prov) = self.load_provenance(&updated.task_id) {
            prov.snapshot_ids.push(snap.id.clone());
            let _ = self.save_provenance(&prov);
        }

        let _ = self.audit.lock().await.append(
            "patch_applied",
            &updated.task_id,
            json!({
                "patch_id": updated.patch_id,
                "rel_path": updated.rel_path,
                "snapshot_id": snap.id,
                "human_exec_trigger": updated.human_exec_trigger_warning,
            }),
        );
        let _ = self.audit.lock().await.flush_checkpoint();
        self.emit_event(
            &updated.task_id,
            "patch_applied",
            &format!("已落地 {} (快照 {})", updated.rel_path, snap.id),
            &json!({ "patch_id": updated.patch_id, "snapshot_id": snap.id }),
        );
        Ok((updated, Some(snap)))
    }

    /// 审批或拒绝权限画像申请。
    pub async fn decide_grant(
        &self,
        request_id: &str,
        approved: bool,
        is_trusted_input: bool,
        approval_token: &str,
    ) -> Result<(PendingGrantRequest, Option<ActiveGrant>), String> {
        let mut reqs = self.pending_grants.lock().await;
        let idx = reqs
            .iter()
            .position(|r| r.request_id == request_id)
            .ok_or_else(|| format!("未找到权限申请 `{request_id}`"))?;
        if reqs[idx].status != "pending" {
            return Err(format!("权限申请 `{request_id}` 已处理"));
        }

        let snap = reqs[idx].clone();
        let payload = format!(
            "grant|{}|{}|{}",
            snap.request_id,
            snap.profile.as_str(),
            snap.command_preview
        );
        self.token_mgr.lock().await.verify_and_consume(
            is_trusted_input,
            &snap.task_id,
            &snap.request_id,
            payload.as_bytes(),
            approval_token,
        )?;

        if !approved {
            reqs[idx].status = "rejected".to_string();
            let updated = reqs[idx].clone();
            drop(reqs);
            let _ = self.audit.lock().await.append(
                "grant_rejected",
                &updated.task_id,
                json!({ "request_id": updated.request_id, "profile": updated.profile.as_str() }),
            );
            return Ok((updated, None));
        }

        let ws_str = self.workspace_canon.display().to_string();
        let grant = self.grants.lock().await.approve_grant(
            &ws_str,
            snap.profile,
            &snap.command_preview,
            Some(3_600_000),
        );
        reqs[idx].status = "approved".to_string();
        let updated = reqs[idx].clone();
        drop(reqs);

        let _ = self.audit.lock().await.append(
            "grant_approved",
            &updated.task_id,
            json!({
                "request_id": updated.request_id,
                "grant_id": grant.grant_id,
                "profile": grant.profile.as_str(),
            }),
        );
        let _ = self.audit.lock().await.flush_checkpoint();
        Ok((updated, Some(grant)))
    }

    /// 撤销已生效授权画像。
    pub async fn revoke_grant(&self, grant_id: &str) -> bool {
        let ok = self.grants.lock().await.revoke(grant_id);
        if ok {
            let _ = self.audit.lock().await.append(
                "grant_revoked",
                "system",
                json!({ "grant_id": grant_id }),
            );
        }
        ok
    }

    /// 回滚到外部 `GIT_DIR` 影子快照。
    pub async fn rollback_snapshot(
        &self,
        snapshot_id: &str,
        is_trusted_input: bool,
    ) -> Result<ShadowSnapshot, String> {
        if !is_trusted_input {
            return Err(
                "安全拦截：回滚快照必须由真实人工交互触发（is_trusted_input=true）".to_string(),
            );
        }
        let snap = self
            .snapshots
            .restore(snapshot_id)
            .map_err(|e| format!("回滚失败: {e}"))?;
        let _ = self.audit.lock().await.append(
            "snapshot_restored",
            "system",
            json!({ "snapshot_id": snap.id, "git_commit": snap.git_commit }),
        );
        let _ = self.audit.lock().await.flush_checkpoint();
        Ok(snap)
    }

    pub async fn shutdown(&self) {
        self.mcp.shutdown_all().await;
        if let Some(p) = self.proxy.lock().await.take() {
            p.shutdown();
        }
        let _ = self.audit.lock().await.flush_checkpoint();
    }

    fn emit_event(&self, task_id: &str, kind: &str, delta: &str, detail: &Value) {
        let _ = self.events_tx.send(AgentEvent {
            task_id: task_id.to_string(),
            kind: kind.to_string(),
            delta: delta.to_string(),
            detail_json: detail.to_string(),
            timestamp_ms: now_unix_ms(),
        });
    }
}

fn canonical_patch_payload(
    task_id: &str,
    patch_id: &str,
    rel_path: &str,
    base_sha256: &str,
    new_sha256: &str,
) -> Vec<u8> {
    format!("patch|{task_id}|{patch_id}|{rel_path}|{base_sha256}|{new_sha256}").into_bytes()
}

struct PreparedTurnContext {
    role_profile: RoleProfile,
    model_binding: ModelBinding,
    egress_mode: DataEgressMode,
    provider_cfg: ProviderConfig,
    loaded_instruction_paths: Vec<String>,
    system_prompt: String,
}

fn derive_session_title(prompt: &str) -> String {
    let first_line = prompt.lines().next().unwrap_or("").trim();
    if first_line.is_empty() {
        return "新会话".to_string();
    }
    let mut out = String::new();
    for ch in first_line.chars().take(36) {
        out.push(ch);
    }
    if first_line.chars().count() > 36 {
        out.push('…');
    }
    out
}

fn agent_tool_specs(mode: ExecutionMode) -> Vec<ToolSpec> {
    let write_desc = match mode {
        ExecutionMode::Advisor => "顾问模式：生成待审代码修改 Diff 队列，等待人工点击确认后再落盘",
        ExecutionMode::Execute => {
            "执行模式：对普通源码自动拍写前外部快照并落盘（触发器文件与脏缓冲区仍自动进待审队列）"
        }
    };
    vec![
        ToolSpec {
            name: "fs_list".to_string(),
            description: "列出工作区内指定相对目录的文件与子目录结构".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "相对工作区目录，默认 ." },
                    "max_depth": { "type": "integer", "description": "递归深度，1..8，默认 3" }
                }
            }),
        },
        ToolSpec {
            name: "fs_read".to_string(),
            description: "读取工作区内指定文件，支持按行号分段读取（返回带行号文本）".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "相对工作区的路径" },
                    "start_line": { "type": "integer", "description": "起始行号（1-based，可选）" },
                    "end_line": { "type": "integer", "description": "结束行号（1-based，单次最多 400 行，可选）" }
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "fs_search".to_string(),
            description:
                "基于 ripgrep 在工作区内检索代码或文本，支持正则、glob 文件过滤与大小写选项"
                    .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "要搜索的文本或正则表达式" },
                    "regex": { "type": "boolean", "description": "是否按正则匹配，默认 false" },
                    "glob": { "type": "string", "description": "文件过滤 glob（如 *.rs），可选" },
                    "case_sensitive": { "type": "boolean", "description": "是否区分大小写，默认 false" },
                    "max_results": { "type": "integer", "description": "最大命中行数（1..300），默认 100" }
                },
                "required": ["query"]
            }),
        },
        ToolSpec {
            name: "fs_edit".to_string(),
            description: format!("局部精确替换文件中的唯一片段（{write_desc}）"),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "目标文件相对路径" },
                    "old_text": { "type": "string", "description": "原文中需精确匹配的唯一片段" },
                    "new_text": { "type": "string", "description": "替换后的新片段" },
                    "summary": { "type": "string", "description": "本次修改说明" }
                },
                "required": ["path", "old_text", "new_text"]
            }),
        },
        ToolSpec {
            name: "fs_delete".to_string(),
            description: format!("删除工作区单个文件（{write_desc}）"),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "目标文件相对路径" },
                    "summary": { "type": "string", "description": "删除原因说明" }
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "git_status".to_string(),
            description: "只读查看当前工作区 Git 分支与变更状态".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        ToolSpec {
            name: "git_diff".to_string(),
            description: "只读查看未暂存或已暂存的 Git 差异（支持指定单个相对路径）".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "可选目标文件相对路径" },
                    "staged": { "type": "boolean", "description": "是否查看已暂存区差异，默认 false" }
                }
            }),
        },
        ToolSpec {
            name: "git_log".to_string(),
            description: "只读查看近期 Git 提交历史".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "description": "返回提交条数（1..50），默认 15" },
                    "path": { "type": "string", "description": "可选限定文件相对路径" }
                }
            }),
        },
        ToolSpec {
            name: "lsp_diagnostics".to_string(),
            description: "查询工作区隔离 LSP 的当前编译诊断/错误列表".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "目标文件相对路径（用于推断语言与优先过滤）" }
                }
            }),
        },
        ToolSpec {
            name: "lsp_symbols".to_string(),
            description: "查询工作区隔离 LSP 的工作区符号（函数、结构体、类型等）".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "符号名称或前缀关键字" }
                },
                "required": ["query"]
            }),
        },
        ToolSpec {
            name: "proc_exec".to_string(),
            description: "在 OS 沙箱隔离环境下运行验证/构建/诊断命令".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "program": { "type": "string", "description": "可执行程序名" },
                    "args": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["program"]
            }),
        },
        ToolSpec {
            name: "fs_propose_patch".to_string(),
            description: format!("整文件写入或创建新文件（{write_desc}）"),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "目标文件相对路径" },
                    "new_content": { "type": "string", "description": "修改后的完整文件内容" },
                    "summary": { "type": "string", "description": "补丁摘要说明" }
                },
                "required": ["path", "new_content"]
            }),
        },
    ]
}

fn collect_dir_tree(
    root: &Path,
    dir: &Path,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<String>,
) {
    if depth >= max_depth || out.len() >= 250 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name == ".git" || name == "target" || name == "node_modules" {
            continue;
        }
        let rel = path.strip_prefix(root).unwrap_or(&path).display();
        let indent = "  ".repeat(depth);
        if path.is_dir() {
            out.push(format!("{indent}{rel}/"));
            collect_dir_tree(root, &path, depth + 1, max_depth, out);
        } else {
            out.push(format!("{indent}{rel}"));
        }
        if out.len() >= 250 {
            return;
        }
    }
}

fn format_numbered_lines(
    rel_path: &str,
    content: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
    max_lines: usize,
    max_bytes: usize,
) -> String {
    let all_lines: Vec<&str> = content.lines().collect();
    let total = all_lines.len();
    if total == 0 {
        return format!("// {rel_path} (0 lines, empty file)");
    }
    let start = start_line.unwrap_or(1).max(1).min(total);
    let default_end = start.saturating_add(max_lines.saturating_sub(1)).min(total);
    let requested_end = end_line.unwrap_or(default_end).max(start).min(total);
    let actual_end = requested_end
        .min(start.saturating_add(max_lines.saturating_sub(1)))
        .min(total);

    let mut out = format!("// {rel_path} (lines {start}-{actual_end} of {total})\n");
    for (idx, line) in all_lines[(start - 1)..actual_end].iter().enumerate() {
        let line_no = start + idx;
        let formatted = format!("{line_no:>4} | {line}\n");
        if out.len() + formatted.len() > max_bytes {
            out.push_str(&format!(
                "... [达到 {max_bytes}B 输出上限，已停止于第 {} 行]\n",
                line_no.saturating_sub(1)
            ));
            break;
        }
        out.push_str(&formatted);
    }
    if actual_end < requested_end {
        out.push_str(&format!(
            "... [单次最多返回 {max_lines} 行，如需后续请继续传 start_line={}]\n",
            actual_end + 1
        ));
    }
    out.trim_end_matches('\n').to_string()
}

fn match_simple_glob(rel: &str, glob: &str) -> bool {
    if glob.is_empty() {
        return true;
    }
    if let Some(ext) = glob.strip_prefix("*.") {
        return rel.ends_with(&format!(".{ext}"));
    }
    if let Some(suffix) = glob.strip_prefix('*') {
        return rel.ends_with(suffix);
    }
    if let Some(prefix) = glob.strip_suffix('*') {
        return rel.starts_with(prefix);
    }
    rel.contains(glob)
}

fn collect_search_hits_filtered(
    root: &Path,
    dir: &Path,
    query: &str,
    glob: &str,
    case_sensitive: bool,
    max_results: usize,
    out: &mut Vec<String>,
) {
    if out.len() >= max_results {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    let needle_lower = if case_sensitive {
        String::new()
    } else {
        query.to_ascii_lowercase()
    };
    for path in paths {
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name == ".git" || name == "target" || name == "node_modules" {
            continue;
        }
        if path.is_dir() {
            collect_search_hits_filtered(
                root,
                &path,
                query,
                glob,
                case_sensitive,
                max_results,
                out,
            );
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .display()
                .to_string();
            if !match_simple_glob(&rel, glob) {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path) {
                for (idx, line) in text.lines().enumerate() {
                    let matched = if case_sensitive {
                        line.contains(query)
                    } else {
                        line.to_ascii_lowercase().contains(&needle_lower)
                    };
                    if matched {
                        out.push(format!("{rel}:{}: {line}", idx + 1));
                        if out.len() >= max_results {
                            return;
                        }
                    }
                }
            }
        }
    }
}

fn parse_mention_spec(raw: &str) -> (&str, Option<(usize, usize)>) {
    if let Some((path_part, range_part)) = raw.rsplit_once(':')
        && !path_part.is_empty()
    {
        if let Some((s, e)) = range_part.split_once('-')
            && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
            && start >= 1
            && end >= start
        {
            return (path_part, Some((start, end)));
        }
        if let Ok(line) = range_part.parse::<usize>()
            && line >= 1
        {
            return (path_part, Some((line, line)));
        }
    }
    (raw, None)
}

fn is_sensitive_mention_path(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let file_name = Path::new(&lower)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    lower == ".git"
        || lower.starts_with(".git/")
        || file_name == ".env"
        || file_name.starts_with(".env.")
        || file_name.ends_with(".key")
        || file_name.ends_with(".pem")
        || lower == "credentials.json"
        || lower.ends_with("/credentials.json")
}

/// 展开 prompt 中的 `@path` / `@path:start-end` 工作区文件与目录引用，自动跳过邮箱与越界路径。
pub fn expand_at_mentions(workspace_canon: &Path, prompt: &str) -> (String, Vec<String>) {
    let mut blocks = Vec::new();
    let mut referenced_paths = Vec::new();
    let mut seen: HashSet<(String, Option<(usize, usize)>)> = HashSet::new();
    let mut total_bytes = 0usize;
    const TOTAL_BUDGET_BYTES: usize = 24 * 1024;

    let chars: Vec<(usize, char)> = prompt.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let (byte_pos, ch) = chars[i];
        if ch != '@' {
            i += 1;
            continue;
        }
        // 前导字符必须为空白或常见标点，避免把 user@example.com 误认为文件引用
        let prev_ok = if i == 0 {
            true
        } else {
            let prev = chars[i - 1].1;
            prev.is_whitespace()
                || matches!(
                    prev,
                    '(' | '[' | '{' | '"' | '\'' | '，' | '。' | '：' | '；' | '、' | '（' | '【'
                )
        };
        if !prev_ok {
            i += 1;
            continue;
        }
        let start_byte = byte_pos + ch.len_utf8();
        let mut j = i + 1;
        while j < chars.len() {
            let c = chars[j].1;
            if c.is_whitespace()
                || matches!(
                    c,
                    ',' | ';'
                        | '!'
                        | '?'
                        | ')'
                        | ']'
                        | '}'
                        | '"'
                        | '\''
                        | '<'
                        | '>'
                        | '，'
                        | '。'
                        | '；'
                        | '：'
                        | '、'
                        | '！'
                        | '？'
                        | '）'
                        | '】'
                )
            {
                break;
            }
            j += 1;
        }
        let end_byte = if j < chars.len() {
            chars[j].0
        } else {
            prompt.len()
        };
        let raw_token = prompt[start_byte..end_byte].trim_end_matches(['.', ':']);
        i = j;

        if raw_token.is_empty() {
            continue;
        }
        let (path_raw, line_range) = parse_mention_spec(raw_token);
        let rel = path_raw.trim().replace('\\', "/");
        if rel.is_empty()
            || rel.starts_with('/')
            || rel.contains("..")
            || is_sensitive_mention_path(&rel)
        {
            continue;
        }
        let dedup_key = (rel.clone(), line_range);
        if !seen.insert(dedup_key) {
            continue;
        }
        let Some(target) = ensure_inside_workspace(workspace_canon, Path::new(&rel)) else {
            continue;
        };
        if total_bytes >= TOTAL_BUDGET_BYTES {
            break;
        }

        let remaining = TOTAL_BUDGET_BYTES.saturating_sub(total_bytes);
        let snippet = if target.is_file() {
            let Ok(bytes) = fs::read(&target) else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);
            let (s, e) = match line_range {
                Some((a, b)) => (Some(a), Some(b)),
                None => (Some(1), Some(200)),
            };
            format_numbered_lines(&rel, &text, s, e, 200, remaining.min(8192))
        } else if target.is_dir() {
            let mut tree = Vec::new();
            collect_dir_tree(workspace_canon, &target, 0, 2, &mut tree);
            if tree.is_empty() {
                format!("// {rel}/ (空目录)")
            } else {
                format!("// {rel}/ (目录树)\n{}", tree.join("\n"))
            }
        } else {
            continue;
        };

        total_bytes = total_bytes.saturating_add(snippet.len());
        referenced_paths.push(if let Some((a, b)) = line_range {
            format!("{rel}:{a}-{b}")
        } else {
            rel
        });
        blocks.push(snippet);
    }

    if blocks.is_empty() {
        (prompt.to_string(), referenced_paths)
    } else {
        let joined = format!(
            "{prompt}\n\n<referenced_context>\n{}\n</referenced_context>",
            blocks.join("\n\n")
        );
        (joined, referenced_paths)
    }
}

fn build_simple_unified_diff(rel_path: &str, old: &str, new: &str) -> String {
    let mut out = format!("--- a/{rel_path}\n+++ b/{rel_path}\n");
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    out.push_str(&format!(
        "@@ -1,{} +1,{} @@\n",
        old_lines.len(),
        new_lines.len()
    ));
    let mut i = 0usize;
    let mut j = 0usize;
    while i < old_lines.len() || j < new_lines.len() {
        match (old_lines.get(i), new_lines.get(j)) {
            (Some(o), Some(n)) if o == n => {
                out.push_str(&format!(" {o}\n"));
                i += 1;
                j += 1;
            }
            (Some(o), Some(n)) => {
                out.push_str(&format!("-{o}\n"));
                out.push_str(&format!("+{n}\n"));
                i += 1;
                j += 1;
            }
            (Some(o), None) => {
                out.push_str(&format!("-{o}\n"));
                i += 1;
            }
            (None, Some(n)) => {
                out.push_str(&format!("+{n}\n"));
                j += 1;
            }
            (None, None) => break,
        }
    }
    out
}

fn trim_messages_if_needed(messages: &mut [ChatMessage], char_budget: usize) -> bool {
    let total_chars = |msgs: &[ChatMessage]| -> usize {
        msgs.iter()
            .map(|m| {
                m.content
                    .iter()
                    .map(|b| match b {
                        ContentBlock::Text { text } | ContentBlock::Reasoning { text } => {
                            text.len()
                        }
                        ContentBlock::ToolResult { content, .. } => content.len(),
                        ContentBlock::ToolCall { name, .. } => name.len() + 32,
                        ContentBlock::ImageRef { .. } => 64,
                    })
                    .sum::<usize>()
            })
            .sum()
    };

    if total_chars(messages) <= char_budget {
        return false;
    }

    let mut trimmed = false;
    for msg in messages.iter_mut().skip(2) {
        if total_chars_slice_check(&msg.content) <= 200 {
            continue;
        }
        if msg.role == ChatRole::Tool {
            for b in &mut msg.content {
                if let ContentBlock::ToolResult { content, .. } = b
                    && content.len() > 240
                {
                    *content = format!("{}...\n[历史工具输出已按预算裁剪]", &content[..200]);
                    trimmed = true;
                }
            }
        }
    }
    trimmed
}

fn total_chars_slice_check(blocks: &[ContentBlock]) -> usize {
    blocks
        .iter()
        .map(|b| match b {
            ContentBlock::ToolResult { content, .. } => content.len(),
            _ => 0,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "harnix-agent-rt-{name}-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn execute_mode_fs_list_fs_edit_and_trigger_downgrade() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio");
        rt.block_on(async {
            let root = temp_test_dir("exec");
            let ws = root.join("ws");
            let state = root.join("state");
            fs::create_dir_all(ws.join(".cargo")).expect("mkdir");
            fs::write(ws.join("src_demo.rs"), "fn alpha() -> i32 {\n    1\n}\n").expect("write");

            let runtime = AgentRuntime::open(
                ws.clone(),
                state.clone(),
                state.join("checkpoint.json"),
                AgentRuntimeConfig::default(),
            )
            .expect("open runtime");

            let listing = runtime.tool_fs_list("", 2).expect("fs_list");
            assert!(listing.contains("src_demo.rs"));

            let mut prov = TaskProvenance {
                task_id: "task-test-exec".to_string(),
                workspace_root: ws.display().to_string(),
                role: "implementer".to_string(),
                prompt: "测试".to_string(),
                model_binding: ModelBinding {
                    provider: "deepseek".to_string(),
                    model: "deepseek-chat".to_string(),
                    source_layer: "test".to_string(),
                    fallbacks: Vec::new(),
                    warnings: Vec::new(),
                },
                egress_mode: DataEgressMode::CloudDirect,
                loaded_instructions: Vec::new(),
                degradations: Vec::new(),
                messages: Vec::new(),
                tool_records: Vec::new(),
                patch_ids: Vec::new(),
                snapshot_ids: Vec::new(),
                assistant_summary: String::new(),
                total_input_tokens: 0,
                total_output_tokens: 0,
                status: "running".to_string(),
                error: None,
                created_ms: now_unix_ms(),
                finished_ms: None,
            };

            // Execute 模式正常精确编辑：应创建快照并直接落盘。
            let new_src = runtime
                .compute_exact_edit_content("src_demo.rs", "    1\n", "    42\n")
                .expect("exact edit");
            let out = runtime
                .apply_or_propose_write(
                    "task-test-exec",
                    Some("sess-1"),
                    ExecutionMode::Execute,
                    "src_demo.rs",
                    &new_src,
                    "改成 42",
                    &[],
                    &mut prov,
                )
                .await
                .expect("apply write");
            assert!(out.contains("已写入 `src_demo.rs`"));
            assert_eq!(
                fs::read_to_string(ws.join("src_demo.rs")).expect("read"),
                "fn alpha() -> i32 {\n    42\n}\n"
            );
            assert!(runtime.pending_patches.lock().await.is_empty());

            // 命中人类执行触发器（.cargo/config.toml）：即使 Execute 模式也必须退回待审队列。
            let downgrade = runtime
                .apply_or_propose_write(
                    "task-test-exec",
                    Some("sess-1"),
                    ExecutionMode::Execute,
                    ".cargo/config.toml",
                    "[build]\njobs = 4\n",
                    "写入 cargo 配置",
                    &[],
                    &mut prov,
                )
                .await
                .expect("downgrade");
            assert!(downgrade.contains("执行模式安全降级"));
            assert!(!ws.join(".cargo/config.toml").exists());
            assert_eq!(runtime.pending_patches.lock().await.len(), 1);

            // 会话持久化 / 列表 / 读取 / 删除。
            let session = AgentSession {
                session_id: "sess-1".to_string(),
                title: "测试会话".to_string(),
                workspace_root: ws.display().to_string(),
                mode: ExecutionMode::Execute,
                role: "implementer".to_string(),
                provider: "deepseek".to_string(),
                model: "deepseek-chat".to_string(),
                messages: vec![ChatMessage::text(ChatRole::User, "修改返回值")],
                tool_records: Vec::new(),
                patch_ids: Vec::new(),
                snapshot_ids: prov.snapshot_ids.clone(),
                total_input_tokens: 10,
                total_output_tokens: 20,
                status: "completed".to_string(),
                error: None,
                created_ms: 100,
                updated_ms: 200,
            };
            runtime.save_session(&session).expect("save session");
            assert_eq!(runtime.list_sessions().expect("list").len(), 1);
            let loaded = runtime.load_session("sess-1").expect("load");
            assert_eq!(loaded.title, "测试会话");
            assert!(runtime.delete_session("sess-1").expect("delete"));
            assert!(runtime.list_sessions().expect("list empty").is_empty());

            let _ = fs::remove_dir_all(&root);
        });
    }

    #[test]
    fn fs_read_range_search_delete_and_at_mentions() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio");
        rt.block_on(async {
            let root = temp_test_dir("tools-b");
            let ws = root.join("ws");
            let state = root.join("state");
            fs::create_dir_all(ws.join("src")).expect("mkdir");
            fs::write(
                ws.join("src/sample.rs"),
                "line one\nline two NEEDLE\nline three\nline four\n",
            )
            .expect("write sample");
            fs::write(ws.join(".env"), "SECRET=123456\n").expect("write env");

            let runtime = AgentRuntime::open(
                ws.clone(),
                state.clone(),
                state.join("checkpoint.json"),
                AgentRuntimeConfig::default(),
            )
            .expect("open runtime");

            // 1. 分段带行号读取
            let ranged = runtime
                .tool_fs_read_range("src/sample.rs", Some(2), Some(3))
                .expect("read range");
            assert!(ranged.contains("lines 2-3 of 4"));
            assert!(ranged.contains("   2 | line two NEEDLE"));
            assert!(ranged.contains("   3 | line three"));
            assert!(!ranged.contains("line four"));

            // 2. 高级搜索（带 glob 与大小写/回退）
            let hits = runtime
                .tool_fs_search_advanced("needle", false, "*.rs", false, 10)
                .await
                .expect("search");
            assert!(hits.contains("src/sample.rs:2"));

            // 3. @ 引用展开（含行号、跳过邮箱与敏感文件 .env）
            let (expanded, refs) = expand_at_mentions(
                &runtime.workspace_canon,
                "请看 @src/sample.rs:2-3，跳过 user@example.com 与 @.env 与 @../etc/passwd",
            );
            assert_eq!(refs, vec!["src/sample.rs:2-3".to_string()]);
            assert!(expanded.contains("<referenced_context>"));
            assert!(expanded.contains("   2 | line two NEEDLE"));
            assert!(!expanded.contains("SECRET=123456"));

            // 4. fs_delete 在 Advisor 模式下入待审队列，在 Execute 模式下拍快照直删
            let mut prov = TaskProvenance {
                task_id: "task-del-1".to_string(),
                workspace_root: ws.display().to_string(),
                role: "implementer".to_string(),
                prompt: "delete".to_string(),
                model_binding: ModelBinding {
                    provider: "deepseek".to_string(),
                    model: "deepseek-chat".to_string(),
                    source_layer: "test".to_string(),
                    fallbacks: Vec::new(),
                    warnings: Vec::new(),
                },
                egress_mode: DataEgressMode::CloudDirect,
                loaded_instructions: Vec::new(),
                degradations: Vec::new(),
                messages: Vec::new(),
                tool_records: Vec::new(),
                patch_ids: Vec::new(),
                snapshot_ids: Vec::new(),
                assistant_summary: String::new(),
                total_input_tokens: 0,
                total_output_tokens: 0,
                status: "running".to_string(),
                error: None,
                created_ms: now_unix_ms(),
                finished_ms: None,
            };
            let adv_del = runtime
                .tool_fs_delete(
                    "task-del-1",
                    None,
                    ExecutionMode::Advisor,
                    "src/sample.rs",
                    "清理临时文件",
                    &[],
                    &mut prov,
                )
                .await
                .expect("advisor delete");
            assert!(adv_del.contains("[删除请求]"));
            assert!(ws.join("src/sample.rs").exists());

            let exec_del = runtime
                .tool_fs_delete(
                    "task-del-1",
                    None,
                    ExecutionMode::Execute,
                    "src/sample.rs",
                    "确认删除",
                    &[],
                    &mut prov,
                )
                .await
                .expect("execute delete");
            assert!(exec_del.contains("已删除 `src/sample.rs`"));
            assert!(!ws.join("src/sample.rs").exists());
            assert!(!prov.snapshot_ids.is_empty());

            let _ = fs::remove_dir_all(&root);
        });
    }
}
