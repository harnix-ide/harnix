//! 服务端插件核验、导入预览、持久化存储、工作区作用域、审计与访问控制入口。

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use harnix_protocol::{
    PluginApplyReq, PluginApplyResp, PluginCatalogResp, PluginPreviewCapabilityProto,
    PluginPreviewContributionProto, PluginPreviewResp, constant_time_eq,
};
use serde_json::json;

use self::import::{Importer, Preview};
use self::journal::{AuditJournal, RequestLog};
use self::scope::{ScopeManager, WorkspaceCatalog};
use self::store::Store;
use self::verify::VerifyError;

pub mod agent;
pub mod approval;
pub mod author;
pub mod batch;
mod commands;
pub mod config;
pub mod development;
mod edits;
pub mod hooks;
pub mod import;
pub mod journal;
mod management;
pub mod mcp;
pub mod policy;
pub mod process;
pub mod rpc;
pub mod sandbox;
pub mod scope;
pub mod source;
pub mod store;
pub mod svn;
pub mod svn_ui;
pub mod switch;
mod tools;
pub mod ui;
pub mod updates;
pub mod verify;
#[cfg(feature = "wasm-plugins")]
pub mod wasm;

/// 只让操作同一对象的请求排队。最后一个等待者离开后，锁可以释放。
#[derive(Default)]
struct RequestLocks<K>(
    std::sync::Mutex<std::collections::BTreeMap<K, std::sync::Weak<tokio::sync::Mutex<()>>>>,
);

impl<K: Ord> RequestLocks<K> {
    async fn acquire(&self, key: K) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.0.lock().unwrap();
            locks.retain(|_, lock| lock.strong_count() > 0);
            let slot = locks.entry(key).or_default();
            slot.upgrade().unwrap_or_else(|| {
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                *slot = Arc::downgrade(&lock);
                lock
            })
        };
        lock.lock_owned().await
    }
}

/// 本机导入入口专用证明文件名（位于私有 runtime 目录，随服务启动轮换、停机清理）。
pub const PLUGIN_IMPORT_TOKEN_FILENAME: &str = "plugin-import.token";

/// 服务端构造的插件操作上下文（全部身份由已鉴权连接和工作区控制器提供）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestContext {
    pub user_id: String,
    pub client_id: u64,
    pub workspace_root: PathBuf,
    pub catalog_revision: u64,
    pub control_generation: u64,
}

/// 服务端插件子系统统一结构化错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginError {
    pub code: String,
    pub message: String,
}

impl PluginError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for PluginError {}

impl From<VerifyError> for PluginError {
    fn from(err: VerifyError) -> Self {
        Self {
            code: err.code,
            message: err.message,
        }
    }
}

/// 获取当前宿主系统用户名（用于构造 `RequestContext.user_id`）。
pub fn current_host_user() -> String {
    #[cfg(windows)]
    let raw = std::env::var("USERNAME").ok();
    #[cfg(not(windows))]
    let raw = std::env::var("USER").ok();

    raw.filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "local".to_string())
}

type NotifyCatalogFn = Arc<dyn Fn(&Path, u64) + Send + Sync>;
type ControlGenFn = Arc<dyn Fn(&Path) -> u64 + Send + Sync>;

/// 宿主启用的插件运行阶段能力开关。默认值（`declarative_only`）保持 P0–P1b 行为。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RuntimeCapabilities {
    pub hooks_mcp: bool,
    pub declarative_ui: bool,
    pub wasm: bool,
    pub process: bool,
}

impl RuntimeCapabilities {
    pub const fn declarative_only() -> Self {
        Self {
            hooks_mcp: false,
            declarative_ui: false,
            wasm: false,
            process: false,
        }
    }

    pub const fn p1c() -> Self {
        Self {
            hooks_mcp: true,
            declarative_ui: false,
            wasm: false,
            process: false,
        }
    }

    pub const fn p2() -> Self {
        Self {
            hooks_mcp: true,
            declarative_ui: true,
            wasm: false,
            process: false,
        }
    }

    pub const fn p3() -> Self {
        Self {
            hooks_mcp: true,
            declarative_ui: true,
            wasm: true,
            process: false,
        }
    }

    pub const fn p4() -> Self {
        Self::all()
    }

    pub const fn all() -> Self {
        Self {
            hooks_mcp: true,
            declarative_ui: true,
            wasm: true,
            process: true,
        }
    }

    /// 解析逗号分隔的运行时能力开关（`declarative`、`all` 或 `hooks_mcp,declarative_ui,wasm,process`）。
    pub fn parse_csv(spec: &str) -> Result<Self, String> {
        let trimmed = spec.trim();
        if trimmed.is_empty() || trimmed == "declarative" {
            return Ok(Self::declarative_only());
        }
        if trimmed == "all" {
            return Ok(Self::all());
        }
        let mut caps = Self::declarative_only();
        for tok in trimmed.split(',') {
            match tok.trim() {
                "" | "declarative" => {}
                "hooks_mcp" => caps.hooks_mcp = true,
                "declarative_ui" => caps.declarative_ui = true,
                "wasm" => caps.wasm = true,
                "process" => caps.process = true,
                "all" => return Ok(Self::all()),
                other => {
                    return Err(format!(
                        "未知插件运行时能力 `{other}`（可选: declarative, hooks_mcp, declarative_ui, wasm, process, all）"
                    ));
                }
            }
        }
        Ok(caps)
    }
}

#[cfg(test)]
mod runtime_caps_tests {
    use super::RuntimeCapabilities;

    #[test]
    fn parse_csv_handles_default_all_partial_and_invalid() {
        assert_eq!(
            RuntimeCapabilities::parse_csv("").unwrap(),
            RuntimeCapabilities::declarative_only()
        );
        assert_eq!(
            RuntimeCapabilities::parse_csv("declarative").unwrap(),
            RuntimeCapabilities::declarative_only()
        );
        assert_eq!(
            RuntimeCapabilities::parse_csv("all").unwrap(),
            RuntimeCapabilities::all()
        );
        let partial = RuntimeCapabilities::parse_csv("hooks_mcp, wasm").unwrap();
        assert!(partial.hooks_mcp && partial.wasm && !partial.declarative_ui && !partial.process);
        assert!(RuntimeCapabilities::parse_csv("unknown_rt").is_err());
    }
}

/// 核对清单中声明的运行入口是否都被当前宿主的 `RuntimeCapabilities` 允许。
pub fn ensure_manifest_runtime_supported(
    m: &harnix_plugin::Manifest,
    runtimes: RuntimeCapabilities,
) -> Result<(), PluginError> {
    if (m.contributions.hooks.is_some() || m.contributions.mcp_servers.is_some())
        && !runtimes.hooks_mcp
    {
        return Err(PluginError::new(
            "RUNTIME_UNAVAILABLE",
            "当前宿主未启用命令型 Hook 或插件托管 MCP",
        ));
    }
    let needs_wasm = m.runtime.as_ref().is_some_and(|r| r.wasm.is_some())
        || m.contributions
            .tools
            .iter()
            .any(|t| t.handler == Some(harnix_plugin::HandlerKind::Wasm))
        || m.contributions
            .views
            .iter()
            .any(|v| v.handler == Some(harnix_plugin::HandlerKind::Wasm))
        || m.contributions
            .palette_commands
            .iter()
            .any(|c| c.handler == Some(harnix_plugin::HandlerKind::Wasm));
    if needs_wasm && (!runtimes.wasm || !cfg!(feature = "wasm-plugins")) {
        return Err(PluginError::new(
            "RUNTIME_UNAVAILABLE",
            "当前宿主未启用 L2 WASM 运行时",
        ));
    }
    let needs_process = m.runtime.as_ref().is_some_and(|r| r.process.is_some())
        || m.contributions
            .tools
            .iter()
            .any(|t| t.handler == Some(harnix_plugin::HandlerKind::Process))
        || m.contributions
            .views
            .iter()
            .any(|v| v.handler == Some(harnix_plugin::HandlerKind::Process))
        || m.contributions
            .palette_commands
            .iter()
            .any(|c| c.handler == Some(harnix_plugin::HandlerKind::Process));
    if needs_process && !runtimes.process {
        return Err(PluginError::new(
            "RUNTIME_UNAVAILABLE",
            "当前宿主未启用 L3 独立进程运行时",
        ));
    }
    if !m.contributions.views.is_empty() && !runtimes.declarative_ui {
        return Err(PluginError::new(
            "RUNTIME_UNAVAILABLE",
            "当前宿主未启用声明式插件 UI",
        ));
    }
    Ok(())
}

/// WASM 插件提交的待审批修改提议（不直接写入工作区文件）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginEditProposal {
    pub proposal_id: String,
    pub workspace_root: PathBuf,
    pub plugin_id: String,
    pub path: String,
    pub new_content: String,
    pub summary: String,
    pub diff: String,
    user_id: String,
    instance: harnix_plugin::InstanceRef,
    control_generation: u64,
    original: Option<String>,
    digest: String,
}

pub(crate) type EditProposalMap =
    std::sync::Mutex<std::collections::BTreeMap<String, PluginEditProposal>>;

/// 跨窗口声明式 UI 推送协调器（支持 33ms 合并窗口，同时供后台 WASM 实例共享）。
#[derive(Default)]
pub(crate) struct UiPushCoordinator {
    notify_ui: RwLock<Option<NotifyCatalogFn>>,
    ui_revisions: std::sync::Mutex<std::collections::BTreeMap<PathBuf, u64>>,
    last_ui_push: std::sync::Mutex<std::collections::BTreeMap<PathBuf, std::time::Instant>>,
    pending_ui_push: std::sync::Mutex<std::collections::BTreeMap<PathBuf, std::time::Instant>>,
}

impl UiPushCoordinator {
    pub(crate) fn bind(&self, notify_ui: NotifyCatalogFn) {
        *self.notify_ui.write().unwrap() = Some(notify_ui);
    }

    pub(crate) fn notify_view_updated(
        &self,
        ui: &ui::PluginUiHost,
        workspace_root: &Path,
        plugin_id: &str,
        view_id: &str,
        now: std::time::Instant,
    ) {
        let window = std::time::Duration::from_millis(33);
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let recently_pushed = self
            .last_ui_push
            .lock()
            .unwrap()
            .get(workspace_root)
            .is_some_and(|last| now.saturating_duration_since(*last) < window);
        if recently_pushed || ui.should_coalesce(workspace_root, plugin_id, view_id, now_ms) {
            self.pending_ui_push
                .lock()
                .unwrap()
                .entry(workspace_root.to_path_buf())
                .or_insert(now);
            return;
        }
        self.last_ui_push
            .lock()
            .unwrap()
            .insert(workspace_root.to_path_buf(), now);
        self.push_revision(workspace_root);
    }

    fn push_revision(&self, workspace_root: &Path) {
        let rev = {
            let mut revs = self.ui_revisions.lock().unwrap();
            let entry = revs.entry(workspace_root.to_path_buf()).or_insert(0);
            *entry = entry.saturating_add(1);
            *entry
        };
        if let Some(cb) = self.notify_ui.read().unwrap().as_ref() {
            cb(workspace_root, rev);
        }
    }

    pub(crate) fn flush_coalesced(&self, now: std::time::Instant) -> usize {
        let window = std::time::Duration::from_millis(33);
        let ready: Vec<PathBuf> = {
            let mut pending = self.pending_ui_push.lock().unwrap();
            let keys: Vec<PathBuf> = pending
                .iter()
                .filter(|(_, first)| now.saturating_duration_since(**first) >= window)
                .map(|(k, _)| k.clone())
                .collect();
            for k in &keys {
                pending.remove(k);
            }
            keys
        };
        for ws in &ready {
            self.last_ui_push.lock().unwrap().insert(ws.clone(), now);
            self.push_revision(ws);
        }
        ready.len()
    }
}

type L3ActionCancelMap = Arc<
    std::sync::Mutex<
        std::collections::BTreeMap<
            (PathBuf, String),
            std::collections::BTreeMap<u64, Arc<std::sync::atomic::AtomicBool>>,
        >,
    >,
>;

/// `harnixd` 持有的用户级插件宿主：串联导入预览、不可变存储、工作区目录与防篡改审计。
pub struct PluginHost {
    pub(crate) distribution_enabled: bool,
    pub(crate) runtimes: RuntimeCapabilities,
    approvals: std::sync::Mutex<std::collections::BTreeMap<String, approval::Pending>>,
    store: Arc<Store>,
    importer: Arc<Importer>,
    journal: Arc<AuditJournal>,
    requests: Arc<RequestLog>,
    scopes: Arc<ScopeManager>,
    ui: Arc<ui::PluginUiHost>,
    ui_push: Arc<UiPushCoordinator>,
    ui_actions: RequestLocks<(PathBuf, u64)>,
    #[cfg(feature = "wasm-plugins")]
    wasm_runtime: Arc<wasm::WasmRuntimeHost>,
    l3_supervisor: Arc<process::L3Supervisor>,
    l3_action_cancels: L3ActionCancelMap,
    mcp_processes: Arc<std::sync::Mutex<mcp::ManagedMcpRegistry>>,
    lsp: RwLock<Option<Arc<crate::lsp::LspManager>>>,
    edit_proposals: Arc<EditProposalMap>,
    edit_write: std::sync::Mutex<()>,
    notify_catalog: RwLock<Option<NotifyCatalogFn>>,
    control_gen: RwLock<Option<ControlGenFn>>,
    import_proof: RwLock<Option<String>>,
}

impl PluginHost {
    /// 以显式插件根目录初始化宿主（正式服务传用户主目录下 `.harnix`，测试传临时目录）。
    pub fn open(home: &Path) -> Result<Self, PluginError> {
        Self::open_with_runtimes(home, RuntimeCapabilities::declarative_only())
    }

    /// 按显式运行阶段能力打开插件宿主。
    pub fn open_with_runtimes(
        home: &Path,
        runtimes: RuntimeCapabilities,
    ) -> Result<Self, PluginError> {
        let store = Arc::new(Store::open_with_runtimes(home, runtimes)?);
        let mut importer = Importer::new(store.staging_dir());
        if runtimes.process {
            importer.limits = import::ImportLimits::for_process_runtime();
        }
        importer.runtimes = runtimes;
        let importer = Arc::new(importer);
        let journal = Arc::new(AuditJournal::open(home)?);
        let requests = Arc::new(RequestLog::new());
        let scopes = Arc::new(ScopeManager::new(Arc::clone(&store)));
        Ok(Self {
            // 停用分发只影响下次启动的协商，保留原目录和风险记录。
            distribution_enabled: matches!(std::fs::symlink_metadata(home.join("plugins/disable-distribution")),Err(e) if e.kind()==std::io::ErrorKind::NotFound),
            runtimes,
            approvals: Default::default(),
            store,
            importer,
            journal,
            requests,
            scopes,
            ui: Arc::new(ui::PluginUiHost::new()),
            ui_push: Arc::new(UiPushCoordinator::default()),
            ui_actions: RequestLocks::default(),
            #[cfg(feature = "wasm-plugins")]
            wasm_runtime: Arc::new(wasm::WasmRuntimeHost::new()),
            l3_supervisor: Arc::new(process::L3Supervisor::new()),
            l3_action_cancels: Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new())),
            mcp_processes: Arc::new(std::sync::Mutex::new(mcp::ManagedMcpRegistry::default())),
            lsp: RwLock::new(None),
            edit_proposals: Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new())),
            edit_write: std::sync::Mutex::new(()),
            notify_catalog: RwLock::new(None),
            control_gen: RwLock::new(None),
            import_proof: RwLock::new(None),
        })
    }

    fn require_grant(
        &self,
        ctx: &RequestContext,
        id: &str,
        action: harnix_plugin::Action,
    ) -> Result<(), PluginError> {
        self.check_running(&ctx.workspace_root, id)?;
        let snap = self.snapshot(&ctx.workspace_root);
        if snap.revision != ctx.catalog_revision
            || snap.workspace_root != ctx.workspace_root
            || self.current_control_gen_fn(ctx.control_generation)(&ctx.workspace_root)
                != ctx.control_generation
        {
            return Err(batch::stale());
        }
        let pkg = &snap.resources.get(id).ok_or_else(batch::stale)?.package;
        let instance = &snap.instances.get(id).ok_or_else(batch::stale)?.reference;
        let batch = self.store.batch(&ctx.workspace_root)?;
        let (decision, reason) = harnix_plugin::decide_with_reason(
            &harnix_plugin::CallContext {
                user_id: ctx.user_id.clone(),
                workspace: batch.canonical_root,
                package: pkg.package_ref.clone(),
                target_instance: instance.clone(),
                active_instance: Some(instance.clone()),
                has_workspace_access: true,
                has_write_control: true,
                caller_allows: true,
                manifest_capabilities: pkg.manifest.capabilities.clone(),
                grants: batch.grants.grants.get(id).cloned().unwrap_or_default(),
                host_policy_denies: vec![],
                agent_limits: Default::default(),
                interactive: false,
            },
            &action,
        );
        if decision != harnix_plugin::Decision::Allow {
            return Err(PluginError::new("CAPABILITY_DENIED", reason));
        }
        Ok(())
    }

    fn require_view_grant(
        &self,
        ctx: &RequestContext,
        plugin_id: &str,
        slot: &str,
        view: &str,
    ) -> Result<(), PluginError> {
        self.require_grant(
            ctx,
            plugin_id,
            harnix_plugin::Action {
                resource: "ui".into(),
                action: if slot == "statusbar_item" {
                    "statusbar"
                } else {
                    "panel"
                }
                .into(),
                target: format!("{slot}:{view}"),
                requires_write_control: false,
                is_text_declaration_only: false,
            },
        )
    }

    pub fn l3_supervisor(&self) -> &Arc<process::L3Supervisor> {
        &self.l3_supervisor
    }

    /// 绑定工作区 LSP 管理器，供 WASM `query_diagnostics_batch` 查询诊断。
    pub fn bind_lsp(&self, lsp: Arc<crate::lsp::LspManager>) {
        *self.lsp.write().unwrap() = Some(lsp);
    }

    /// 绑定声明式 UI 跨窗口变更推送回调。
    pub fn bind_ui_notify(&self, notify_ui: NotifyCatalogFn) {
        self.ui_push.bind(notify_ui);
    }

    /// 列出某工作区下由 WASM 插件提交的待审批修改提议。
    pub fn pending_edit_proposals(&self, workspace_root: &Path) -> Vec<PluginEditProposal> {
        let canon = workspace_root
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.to_path_buf());
        self.edit_proposals
            .lock()
            .unwrap()
            .values()
            .filter(|p| p.workspace_root == canon)
            .cloned()
            .collect()
    }

    /// 只给订阅事件且有权读取内容的插件入队。
    pub fn emit_workspace_event(&self, workspace_root: &Path, kind: &str, payload_json: &str) {
        #[cfg(feature = "wasm-plugins")]
        if self.runtimes.wasm {
            let canon = workspace_root
                .canonicalize()
                .unwrap_or_else(|_| workspace_root.to_path_buf());
            let snap = self.snapshot(&canon);
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            if snap.instances.is_empty() {
                return;
            }
            let Ok(payload) = serde_json::from_str(payload_json) else {
                return;
            };
            let Ok(batch) = self.store.batch(&canon) else {
                return;
            };
            let user = current_host_user();
            for (pid, inst) in &snap.instances {
                if let Some(payload_json) =
                    tools::ToolAccess::wasm(&snap, &batch.grants, &user, pid)
                        .and_then(|access| access.event_payload(kind, &payload))
                {
                    self.wasm_runtime.event_batcher.enqueue(
                        wasm::EventScopeKey {
                            workspace_root: canon.clone(),
                            plugin_id: pid.clone(),
                            instance_id: inst.reference.instance_id.clone(),
                            generation: inst.reference.generation,
                        },
                        wasm::PendingHostEvent {
                            kind: kind.to_owned(),
                            timestamp_ms: ts,
                            payload_json,
                        },
                        std::time::Instant::now(),
                    );
                }
            }
        }
        #[cfg(not(feature = "wasm-plugins"))]
        {
            let _ = (workspace_root, kind, payload_json);
        }
    }

    /// 触发或按 33ms 窗口合并跨窗口声明式 UI 更新推送。
    pub fn notify_ui_view_updated(
        &self,
        workspace_root: &Path,
        plugin_id: &str,
        view_id: &str,
        now: std::time::Instant,
    ) {
        self.ui_push
            .notify_view_updated(&self.ui, workspace_root, plugin_id, view_id, now);
    }

    /// 冲刷达到 33ms 合并窗口的跨窗口 UI 更新推送。
    pub fn flush_coalesced_ui_pushes(&self, now: std::time::Instant) -> usize {
        self.ui_push.flush_coalesced(now)
    }

    pub fn runtimes(&self) -> RuntimeCapabilities {
        self.runtimes
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    pub fn journal(&self) -> &Arc<AuditJournal> {
        &self.journal
    }

    pub fn requests(&self) -> &Arc<RequestLog> {
        &self.requests
    }

    pub fn scopes(&self) -> &Arc<ScopeManager> {
        &self.scopes
    }

    pub fn ui(&self) -> &Arc<ui::PluginUiHost> {
        &self.ui
    }

    /// 绑定工作区控制器的目录变更通知与控制权代次查询回调。
    pub fn bind_access_hooks(&self, notify: NotifyCatalogFn, control_gen: ControlGenFn) {
        *self.notify_catalog.write().unwrap() = Some(notify);
        *self.control_gen.write().unwrap() = Some(control_gen);
    }

    /// 设置当前服务端实例的本机导入证明（`plugin-import.token`）。
    pub fn set_import_proof(&self, proof: String) {
        *self.import_proof.write().unwrap() = Some(proof);
    }

    /// 核对本机导入证明（仅本机预览和确认安装时校验，常量时间比较，绝不写入日志或目录）。
    pub fn verify_local_proof(&self, provided: &str) -> Result<(), PluginError> {
        let expected = self.import_proof.read().unwrap().clone();
        let Some(expected) = expected else {
            return Ok(());
        };
        if provided.is_empty() {
            return Err(PluginError::new(
                "LOCAL_PROOF_REQUIRED",
                "缺少本机导入证明，仅允许从本机桌面工作台导入本地插件目录",
            ));
        }
        if !constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
            return Err(PluginError::new(
                "LOCAL_PROOF_INVALID",
                "本机导入证明校验失败",
            ));
        }
        Ok(())
    }

    /// 读取指定工作区当前的不可变目录快照。
    pub fn snapshot(&self, root: &Path) -> Arc<WorkspaceCatalog> {
        self.scopes.snapshot(root)
    }

    /// 获取工作区协议格式目录响应。
    pub fn catalog_proto(&self, root: &Path, known_revision: Option<u64>) -> PluginCatalogResp {
        self.snapshot(root).to_proto(known_revision)
    }

    /// 预览本地插件目录，返回带一次性票据的只读摘要。
    pub fn preview(&self, ctx: &RequestContext, source: &Path) -> Result<Preview, PluginError> {
        self.importer.cleanup_expired();
        let res = self.importer.preview(ctx, source);
        match &res {
            Ok(p) => {
                let _ = self.journal.record(
                    "plugin_preview",
                    &ctx.user_id,
                    &ctx.workspace_root,
                    &p.id,
                    "ok",
                    json!({
                        "version": p.version,
                        "digest": p.digest,
                        "runs_external_code": p.runs_external_code,
                    }),
                );
            }
            Err(e) => {
                let _ = self.journal.record(
                    "plugin_preview",
                    &ctx.user_id,
                    &ctx.workspace_root,
                    "",
                    "denied",
                    json!({ "error_code": e.code }),
                );
            }
        }
        res
    }

    /// 预览结果转协议响应。
    pub fn preview_to_proto(preview: Preview) -> PluginPreviewResp {
        PluginPreviewResp {
            ticket: preview.ticket,
            source: preview.source,
            version: preview.version,
            digest: preview.digest,
            contributions: preview
                .contributions
                .into_iter()
                .map(|c| PluginPreviewContributionProto {
                    kind: c.kind,
                    local_name: c.local_name,
                    title: c.title,
                })
                .collect(),
            expires_ms: preview.expires_ms,
            plugin_id: preview.id,
            name: preview.name,
            capabilities: preview
                .capabilities
                .into_iter()
                .map(|cap| PluginPreviewCapabilityProto {
                    resource: cap.resource,
                    action: cap.action,
                    scope: cap.scope,
                })
                .collect(),
            runs_external_code: preview.runs_external_code,
        }
    }

    /// 取消预览票据并立即清理暂存目录。
    pub fn cancel_preview(&self, client: u64, ticket: &str) -> Result<(), PluginError> {
        self.importer.cancel(client, ticket)
    }

    /// 连接断开时清理该连接残留的未确认预览票据与暂存目录。
    pub fn cleanup_client(&self, client: u64) {
        self.importer.cleanup_for_client(client);
        self.ui.cleanup_client(client);
        self.approvals
            .lock()
            .unwrap()
            .retain(|_, p| p.ctx.client_id != client);
    }

    /// 执行安装、安装并启用、启用、停用或取消预览操作。
    pub fn apply(
        &self,
        ctx: &RequestContext,
        req: &PluginApplyReq,
    ) -> Result<PluginApplyResp, PluginError> {
        let canon_root = ctx
            .workspace_root
            .canonicalize()
            .unwrap_or_else(|_| ctx.workspace_root.clone());
        let old_revision = self.snapshot(&canon_root).revision;

        match req.action.as_str() {
            "cancel" => {
                self.importer.cancel(ctx.client_id, &req.ticket)?;
                let _ = self.journal.record(
                    "plugin_preview_cancel",
                    &ctx.user_id,
                    &canon_root,
                    "",
                    "ok",
                    json!({ "action": "cancel" }),
                );
                Ok(PluginApplyResp {
                    installed: false,
                    enabled: false,
                    revision: old_revision,
                    error_message: String::new(),
                    plugin_id: String::new(),
                })
            }
            "install" | "install_enable" => {
                let enable_after = req.action == "install_enable";
                // 高风险前置审计：写入失败则直接阻断一切副作用
                self.journal.record(
                    "plugin_install_begin",
                    &ctx.user_id,
                    &canon_root,
                    "",
                    "pending",
                    json!({
                        "action": req.action,
                        "expected_revision": req.expected_revision,
                    }),
                )?;

                let staged = self.importer.confirm(ctx, &req.ticket)?;
                let name = staged.verified.package.manifest.name.clone();
                let source_label =
                    store::format_source_label("local_copy", staged.source_dir.to_str());
                let pkg_ref = self.store.install(staged)?;
                let installed = harnix_protocol::PluginPackageStatusProto {
                    plugin_id: pkg_ref.id.clone(),
                    name,
                    version: pkg_ref.version.clone(),
                    content_sha256: pkg_ref.content_sha256.clone(),
                    source_label,
                    installed: true,
                    state: "Installed".into(),
                    ..Default::default()
                };
                let _ = self.journal.record(
                    "plugin_install_commit",
                    &ctx.user_id,
                    &canon_root,
                    &pkg_ref.id,
                    "ok",
                    json!({
                        "version": pkg_ref.version,
                        "digest": pkg_ref.content_sha256,
                    }),
                );

                let activation = enable_after.then(|| {
                    self.enable_in_workspace(ctx, &canon_root, &pkg_ref.id, req.expected_revision)
                });
                let preserve = matches!(activation, Some(Err(_))).then_some(canon_root.as_path());
                for (root, revision) in self.scopes.note_installed(installed, preserve) {
                    self.broadcast_catalog_changed(&root, revision)?;
                }
                let Some(activation) = activation else {
                    let current = self.snapshot(&canon_root);
                    return Ok(PluginApplyResp {
                        installed: true,
                        enabled: current.enabled_ids().contains(&pkg_ref.id),
                        revision: current.revision,
                        error_message: String::new(),
                        plugin_id: pkg_ref.id,
                    });
                };

                match activation {
                    Ok(new_rev) => Ok(PluginApplyResp {
                        installed: true,
                        enabled: true,
                        revision: new_rev,
                        error_message: String::new(),
                        plugin_id: pkg_ref.id,
                    }),
                    Err(err) => {
                        let _ = self.journal.record(
                            "plugin_enable_failed",
                            &ctx.user_id,
                            &canon_root,
                            &pkg_ref.id,
                            "failed",
                            json!({ "error_code": err.code }),
                        );
                        // 安装已落盘，仅启用失败：明确返回 installed=true, enabled=false 以便后续重试
                        Ok(PluginApplyResp {
                            installed: true,
                            enabled: false,
                            revision: old_revision,
                            error_message: err.message,
                            plugin_id: pkg_ref.id,
                        })
                    }
                }
            }
            "enable" => {
                let pkg = req.package.as_ref().ok_or_else(|| {
                    PluginError::new("INVALID_REQUEST", "启用操作必须提供目标插件身份")
                })?;
                // 核对锁记录中的已安装身份，不允许请求方伪造摘要或版本
                let lock = self.store.workspace_lock(&canon_root)?;
                let entry = lock.plugins.get(&pkg.plugin_id).ok_or_else(|| {
                    PluginError::new(
                        "PLUGIN_NOT_INSTALLED",
                        format!("插件 `{}` 尚未安装", pkg.plugin_id),
                    )
                })?;
                if (!pkg.version.is_empty() && entry.version != pkg.version)
                    || (!pkg.content_sha256.is_empty()
                        && entry.content_sha256 != pkg.content_sha256)
                {
                    return Err(PluginError::new(
                        "PACKAGE_MISMATCH",
                        "请求启用的插件版本或摘要与已安装锁记录不一致",
                    ));
                }

                self.journal.record(
                    "plugin_enable_begin",
                    &ctx.user_id,
                    &canon_root,
                    &pkg.plugin_id,
                    "pending",
                    json!({
                        "version": entry.version,
                        "digest": entry.content_sha256,
                    }),
                )?;

                let new_rev = self.enable_in_workspace(
                    ctx,
                    &canon_root,
                    &pkg.plugin_id,
                    req.expected_revision,
                )?;
                Ok(PluginApplyResp {
                    installed: true,
                    enabled: true,
                    revision: new_rev,
                    error_message: String::new(),
                    plugin_id: pkg.plugin_id.clone(),
                })
            }
            "disable" => {
                let pkg = req.package.as_ref().ok_or_else(|| {
                    PluginError::new("INVALID_REQUEST", "停用操作必须提供目标插件身份")
                })?;
                self.journal.record(
                    "plugin_disable_begin",
                    &ctx.user_id,
                    &canon_root,
                    &pkg.plugin_id,
                    "pending",
                    json!({ "expected_revision": req.expected_revision }),
                )?;

                let gen_fn = self.current_control_gen_fn(ctx.control_generation);
                let new_rev = self.scopes.disable_installed(
                    &canon_root,
                    &pkg.plugin_id,
                    req.expected_revision,
                    ctx.control_generation,
                    gen_fn.as_ref(),
                )?;
                self.broadcast_catalog_changed(&canon_root, new_rev)?;
                let _ = self.journal.record(
                    "plugin_disable_commit",
                    &ctx.user_id,
                    &canon_root,
                    &pkg.plugin_id,
                    "ok",
                    json!({ "revision": new_rev }),
                );
                Ok(PluginApplyResp {
                    installed: true,
                    enabled: false,
                    revision: new_rev,
                    error_message: String::new(),
                    plugin_id: pkg.plugin_id.clone(),
                })
            }
            other => Err(PluginError::new(
                "UNSUPPORTED_ACTION",
                format!("不支持的插件操作 `{other}`"),
            )),
        }
    }

    fn enable_in_workspace(
        &self,
        ctx: &RequestContext,
        canon_root: &Path,
        plugin_id: &str,
        expected_revision: Option<u64>,
    ) -> Result<u64, PluginError> {
        let gen_fn = self.current_control_gen_fn(ctx.control_generation);
        let new_rev = self.scopes.enable_installed(
            canon_root,
            plugin_id,
            expected_revision,
            ctx.control_generation,
            gen_fn.as_ref(),
        )?;
        self.broadcast_catalog_changed(canon_root, new_rev)?;
        let _ = self.journal.record(
            "plugin_enable_commit",
            &ctx.user_id,
            canon_root,
            plugin_id,
            "ok",
            json!({ "revision": new_rev }),
        );
        Ok(new_rev)
    }

    fn current_control_gen_fn(&self, fallback: u64) -> ControlGenFn {
        self.control_gen
            .read()
            .unwrap()
            .clone()
            .unwrap_or_else(|| Arc::new(move |_| fallback))
    }

    /// 对第一方 `harnix.svn` 的 UI、命令和工具操作执行细粒度 `vcs.read` / `vcs.write` 授权校验（未知操作 fail-closed）。
    pub(super) fn require_svn_vcs_grant(
        &self,
        ctx: &RequestContext,
        plugin_id: &str,
        op: &str,
    ) -> Result<(), PluginError> {
        if plugin_id != svn_ui::SVN_PLUGIN_ID {
            return Ok(());
        }
        let (action, target, requires_write_control) = match op {
            "select_mode" | "filter" | "cancel" => return Ok(()),
            "refresh" | "status" | "probe" | "svn.status" | "svn.probe" | "svn_status"
            | "svn_probe" => ("read", "status", false),
            "info" | "svn.info" | "svn_info" => ("read", "info", false),
            "diff" | "svn.diff" | "svn.diff_summarize" | "svn_diff" | "svn_diff_summarize" => {
                ("read", "diff", false)
            }
            "log" | "svn.log" | "svn_log" => ("read", "log", false),
            "ls" | "svn.ls" | "svn_ls" => ("read", "ls", false),
            "commit" | "svn.commit" => ("write", "commit", true),
            "update" | "svn.update" => ("write", "update", true),
            "add" | "svn.add" => ("write", "add", true),
            "revert" | "svn.revert" => ("write", "revert", true),
            "resolve" | "svn.resolve" => ("write", "resolve", true),
            "delete" | "svn.delete" => ("write", "delete", true),
            "move" | "svn.move" => ("write", "move", true),
            "checkout" | "svn.checkout" => ("write", "checkout", true),
            other => {
                return Err(PluginError::new(
                    "CAPABILITY_DENIED",
                    format!("未知 SVN 操作 `{other}`，已拒绝执行"),
                ));
            }
        };
        self.require_grant(
            ctx,
            plugin_id,
            harnix_plugin::Action {
                resource: "vcs".into(),
                action: action.into(),
                target: target.into(),
                requires_write_control,
                is_text_declaration_only: false,
            },
        )
    }

    /// 异步处理声明式插件 UI 动作（内置示范面板直接处理，外部 WASM/L3 视图分发给对应运行时）。
    pub async fn handle_ui_action_async(
        &self,
        ctx: &RequestContext,
        req: &harnix_protocol::PluginUiActionReq,
    ) -> Result<harnix_protocol::PluginUiActionResp, PluginError> {
        // `cancel` 走快路径：严格核对请求与实例身份，不排队等正在阻塞的慢操作释放 `ui_actions` 锁。
        if let Ok(action) = harnix_plugin::ui::parse_action_json(&req.action_json)
            && action.action_id == "cancel"
        {
            let snap = self.snapshot(&ctx.workspace_root);
            let view_decl = snap
                .resources
                .get(&action.identity.plugin_id)
                .and_then(|pkg| {
                    pkg.package
                        .manifest
                        .contributions
                        .views
                        .iter()
                        .find(|v| v.id == action.identity.view_id)
                });
            if view_decl.is_some_and(|v| v.handler == Some(harnix_plugin::HandlerKind::Process))
                && self.runtimes.process
            {
                let req_id = if !req.request_id.trim().is_empty() {
                    req.request_id.trim()
                } else {
                    action.request_id.trim()
                };
                if req_id.is_empty()
                    || req_id.len() > 128
                    || (!action.request_id.is_empty() && action.request_id != req_id)
                {
                    return Err(PluginError::new(
                        "INVALID_REQUEST",
                        "取消请求号缺失、过长或不一致",
                    ));
                }
                let view_decl = view_decl.unwrap();
                let expected_client = (view_decl.slot == "modal_form").then_some(ctx.client_id);
                let active = snap
                    .instances
                    .get(&action.identity.plugin_id)
                    .ok_or_else(|| PluginError::new("PLUGIN_STALE", "目标插件未启用或已卸载"))?;
                if snap.revision != ctx.catalog_revision
                    || self.current_control_gen_fn(ctx.control_generation)(&ctx.workspace_root)
                        != ctx.control_generation
                    || active.reference.instance_id != action.identity.instance_id
                    || active.reference.generation != action.identity.generation
                    || action.identity.workspace_id != ctx.workspace_root.to_string_lossy()
                    || action.identity.client_id != expected_client
                {
                    return Err(PluginError::new("PLUGIN_STALE", "插件视图实例已过期"));
                }
                self.check_running(&ctx.workspace_root, &action.identity.plugin_id)?;
                self.require_view_grant(
                    ctx,
                    &action.identity.plugin_id,
                    &view_decl.slot,
                    &view_decl.id,
                )?;
                let cancelled =
                    self.cancel_process_action(&ctx.workspace_root, &action.identity.plugin_id);
                return Ok(harnix_protocol::PluginUiActionResp {
                    accepted: cancelled,
                    snapshot_json: String::new(),
                    patch_json: String::new(),
                    private_modal_json: String::new(),
                    private_toast_json: String::new(),
                    client_effect_json: String::new(),
                });
            }
        }
        // 同一窗口的重试要等前一次执行完，才能从去重表取到结果。
        let _guard = self
            .ui_actions
            .acquire((ctx.workspace_root.clone(), ctx.client_id))
            .await;
        match self.ui.prepare_action(ctx, req)? {
            ui::PreparedUiAction::Done(resp) => {
                if let Ok(action) = harnix_plugin::ui::parse_action_json(&req.action_json) {
                    self.notify_ui_view_updated(
                        &ctx.workspace_root,
                        &action.identity.plugin_id,
                        &action.identity.view_id,
                        std::time::Instant::now(),
                    );
                }
                Ok(resp)
            }
            ui::PreparedUiAction::External {
                action,
                dedup_key,
                digest,
            } => {
                let snap = self.snapshot(&ctx.workspace_root);
                let Some(active) = snap.instances.get(&action.identity.plugin_id) else {
                    return Err(PluginError::new("PLUGIN_STALE", "目标插件未启用或已卸载"));
                };
                if snap.revision != ctx.catalog_revision
                    || self.current_control_gen_fn(ctx.control_generation)(&ctx.workspace_root)
                        != ctx.control_generation
                    || active.reference.instance_id != action.identity.instance_id
                    || active.reference.generation != action.identity.generation
                {
                    return Err(PluginError::new("PLUGIN_STALE", "插件视图实例已过期"));
                }
                let pkg = snap
                    .resources
                    .get(&action.identity.plugin_id)
                    .ok_or_else(batch::stale)?;
                let view_decl = pkg
                    .package
                    .manifest
                    .contributions
                    .views
                    .iter()
                    .find(|v| v.id == action.identity.view_id)
                    .ok_or_else(|| PluginError::new("PLUGIN_STALE", "插件视图声明不存在"))?;
                self.ui.check_action_view(ctx, &action, &view_decl.slot)?;
                self.check_running(&ctx.workspace_root, &action.identity.plugin_id)?;
                match view_decl.handler {
                    Some(harnix_plugin::HandlerKind::Process) if self.runtimes.process => {
                        self.require_view_grant(
                            ctx,
                            &action.identity.plugin_id,
                            &view_decl.slot,
                            &view_decl.id,
                        )?;
                        self.require_svn_vcs_grant(
                            ctx,
                            &action.identity.plugin_id,
                            &action.action_id,
                        )?;
                        let params_json = serde_json::to_string(&*action)
                            .map_err(|e| PluginError::new("UI_INVALID_ACTION", e.to_string()))?;
                        let side_effectful = matches!(
                            action.action_id.as_str(),
                            "commit"
                                | "update"
                                | "add"
                                | "delete"
                                | "move"
                                | "revert"
                                | "resolve"
                                | "checkout"
                        );
                        let res = self
                            .call_process_with_options(
                                ctx,
                                &action.identity.plugin_id,
                                "views.on_ui_action",
                                params_json,
                                30_000,
                                side_effectful,
                            )
                            .await?;
                        if self.snapshot(&ctx.workspace_root).revision != ctx.catalog_revision
                            || self.current_control_gen_fn(ctx.control_generation)(
                                &ctx.workspace_root,
                            ) != ctx.control_generation
                        {
                            return Err(PluginError::new("PLUGIN_STALE", "插件或控制权已变化"));
                        }
                        let validate_and_register =
                            |raw_snap: &str| -> Result<String, PluginError> {
                                let parsed = harnix_plugin::ui::parse_snapshot_json(raw_snap)
                                    .map_err(|e| {
                                        PluginError::new("UI_INVALID_SNAPSHOT", e.to_string())
                                    })?;
                                let slot_str = match parsed.slot {
                                    harnix_plugin::ui::UiSlot::ModalForm => "modal_form",
                                    harnix_plugin::ui::UiSlot::DrawerTab => "drawer_tab",
                                    harnix_plugin::ui::UiSlot::SidebarSection => "sidebar_section",
                                    harnix_plugin::ui::UiSlot::StatusbarItem => "statusbar_item",
                                    harnix_plugin::ui::UiSlot::AgentToolCard => "agent_tool_card",
                                    harnix_plugin::ui::UiSlot::Toast => "toast",
                                };
                                let expected_client =
                                    parsed.slot.is_private().then_some(ctx.client_id);
                                let declared_ok =
                                    pkg.package.manifest.contributions.views.iter().any(|v| {
                                        v.slot == slot_str
                                            && v.id == parsed.identity.view_id
                                            && v.handler
                                                == Some(harnix_plugin::HandlerKind::Process)
                                    });
                                if parsed.identity.workspace_id != active.reference.workspace
                                    || parsed.identity.plugin_id != action.identity.plugin_id
                                    || parsed.identity.instance_id != active.reference.instance_id
                                    || parsed.identity.generation != active.reference.generation
                                    || parsed.identity.client_id != expected_client
                                    || !declared_ok
                                {
                                    return Err(PluginError::new(
                                        "UI_INVALID_SNAPSHOT",
                                        "L3 返回的视图快照不属于当前实例或未在清单中声明",
                                    ));
                                }
                                self.require_view_grant(
                                    ctx,
                                    &action.identity.plugin_id,
                                    slot_str,
                                    &parsed.identity.view_id,
                                )?;
                                let view_id = parsed.identity.view_id.clone();
                                self.ui.register_view(&ctx.workspace_root, parsed)?;
                                Ok(view_id)
                            };
                        let mut snapshot_json = String::new();
                        let mut private_modal_json = String::new();
                        let mut private_toast_json = String::new();
                        let mut client_effect_json = String::new();
                        let mut updated_views = Vec::new();
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&res.result_json)
                        {
                            if let Some(raw_snap) =
                                val.get("snapshot_json").and_then(|v| v.as_str())
                                && !raw_snap.is_empty()
                            {
                                updated_views.push(validate_and_register(raw_snap)?);
                                snapshot_json = raw_snap.to_owned();
                            }
                            if let Some(extras) =
                                val.get("extra_snapshots_json").and_then(|v| v.as_array())
                            {
                                for raw_extra in extras.iter().filter_map(|v| v.as_str()) {
                                    if !raw_extra.is_empty() {
                                        match validate_and_register(raw_extra) {
                                            Ok(vid) => updated_views.push(vid),
                                            // 缺少附属槽位（如状态栏）授权时只跳过该附属视图，不影响主视图返回。
                                            Err(err) if err.code == "CAPABILITY_DENIED" => {}
                                            Err(err) => return Err(err),
                                        }
                                    }
                                }
                            }
                            if let Some(raw_modal) =
                                val.get("private_modal_json").and_then(|v| v.as_str())
                                && !raw_modal.is_empty()
                            {
                                updated_views.push(validate_and_register(raw_modal)?);
                                private_modal_json = raw_modal.to_owned();
                            }
                            if let Some(raw_toast) =
                                val.get("private_toast_json").and_then(|v| v.as_str())
                                && !raw_toast.is_empty()
                            {
                                updated_views.push(validate_and_register(raw_toast)?);
                                private_toast_json = raw_toast.to_owned();
                            }
                            if let Some(raw_effect) =
                                val.get("client_effect_json").and_then(|v| v.as_str())
                                && !raw_effect.is_empty()
                            {
                                let effect: harnix_plugin::ui::UiButtonAction =
                                    serde_json::from_str(raw_effect).map_err(|_| {
                                        PluginError::new(
                                            "UI_INVALID_ACTION",
                                            "L3 返回的客户端动作格式无效",
                                        )
                                    })?;
                                harnix_plugin::ui::validate_button_action(&effect).map_err(
                                    |e| PluginError::new("UI_INVALID_ACTION", e.to_string()),
                                )?;
                                client_effect_json = raw_effect.to_owned();
                            }
                        }
                        let resp = harnix_protocol::PluginUiActionResp {
                            accepted: true,
                            snapshot_json,
                            patch_json: String::new(),
                            private_modal_json,
                            private_toast_json,
                            client_effect_json,
                        };
                        self.ui.complete_external_action(dedup_key, digest, &resp);
                        let now = std::time::Instant::now();
                        if updated_views.is_empty() {
                            self.notify_ui_view_updated(
                                &ctx.workspace_root,
                                &action.identity.plugin_id,
                                &action.identity.view_id,
                                now,
                            );
                        } else {
                            for vid in updated_views {
                                self.notify_ui_view_updated(
                                    &ctx.workspace_root,
                                    &action.identity.plugin_id,
                                    &vid,
                                    now,
                                );
                            }
                        }
                        Ok(resp)
                    }
                    Some(harnix_plugin::HandlerKind::Wasm) if self.runtimes.wasm => {
                        #[cfg(feature = "wasm-plugins")]
                        {
                            let updated = self
                                .dispatch_wasm_ui_action(ctx, &action, true, true)
                                .await?;
                            let snapshot_json = updated
                                .map(|s| serde_json::to_string(&s))
                                .transpose()
                                .map_err(|e| PluginError::new("UI_ENCODE_ERROR", e.to_string()))?
                                .unwrap_or_default();
                            let resp = harnix_protocol::PluginUiActionResp {
                                accepted: true,
                                snapshot_json,
                                patch_json: String::new(),
                                private_modal_json: String::new(),
                                private_toast_json: String::new(),
                                client_effect_json: String::new(),
                            };
                            self.ui.complete_external_action(dedup_key, digest, &resp);
                            self.notify_ui_view_updated(
                                &ctx.workspace_root,
                                &action.identity.plugin_id,
                                &action.identity.view_id,
                                std::time::Instant::now(),
                            );
                            Ok(resp)
                        }
                        #[cfg(not(feature = "wasm-plugins"))]
                        {
                            let _ = (dedup_key, digest);
                            Err(PluginError::new(
                                "RUNTIME_UNAVAILABLE",
                                "当前构建未包含 WASM 运行时",
                            ))
                        }
                    }
                    _ => Err(PluginError::new(
                        "RUNTIME_UNAVAILABLE",
                        "此插件尚未接入视图动作处理器",
                    )),
                }
            }
        }
    }

    fn broadcast_catalog_changed(
        &self,
        canon_root: &Path,
        revision: u64,
    ) -> Result<(), PluginError> {
        self.mcp_processes.lock().unwrap().reap_cancelled();
        let catalog = self.snapshot(canon_root);
        #[cfg(feature = "wasm-plugins")]
        self.wasm_runtime.sync_catalog(&catalog);
        self.l3_supervisor.sync_catalog(&catalog);
        self.edit_proposals.lock().unwrap().retain(|_, edit| {
            edit.workspace_root != canon_root
                || catalog
                    .instances
                    .get(&edit.plugin_id)
                    .is_some_and(|i| i.reference == edit.instance)
        });
        if self.runtimes.declarative_ui {
            self.ui.catalog_changed(&catalog);
            self.notify_ui_view_updated(canon_root, "*", "*", std::time::Instant::now());
        }
        #[cfg(test)]
        self.store.check_fault(store::FaultPoint::BeforeBroadcast)?;
        if let Some(cb) = self.notify_catalog.read().unwrap().as_ref() {
            cb(canon_root, revision);
        }
        Ok(())
    }
}
