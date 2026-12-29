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
pub mod config;
pub mod development;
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
pub mod switch;
pub mod ui;
pub mod updates;
pub mod verify;
#[cfg(feature = "wasm-plugins")]
pub mod wasm;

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
    #[cfg(feature = "wasm-plugins")]
    wasm_runtime: Arc<wasm::WasmRuntimeHost>,
    mcp_processes: Arc<std::sync::Mutex<mcp::ManagedMcpRegistry>>,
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
            #[cfg(feature = "wasm-plugins")]
            wasm_runtime: Arc::new(wasm::WasmRuntimeHost::new()),
            mcp_processes: Arc::new(std::sync::Mutex::new(mcp::ManagedMcpRegistry::default())),
            notify_catalog: RwLock::new(None),
            control_gen: RwLock::new(None),
            import_proof: RwLock::new(None),
        })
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

    /// 异步处理声明式插件 UI 动作（内置示范面板直接处理，外部 WASM 视图分发给组件）。
    pub async fn handle_ui_action_async(
        &self,
        ctx: &RequestContext,
        req: &harnix_protocol::PluginUiActionReq,
    ) -> Result<harnix_protocol::PluginUiActionResp, PluginError> {
        match self.ui.prepare_action(ctx, req)? {
            ui::PreparedUiAction::Done(resp) => Ok(resp),
            ui::PreparedUiAction::External {
                action,
                dedup_key,
                digest,
            } => {
                let snap = self.snapshot(&ctx.workspace_root);
                let Some(active) = snap.instances.get(&action.identity.plugin_id) else {
                    return Err(PluginError::new("PLUGIN_STALE", "目标插件未启用或已卸载"));
                };
                if active.reference.instance_id != action.identity.instance_id
                    || active.reference.generation != action.identity.generation
                {
                    return Err(PluginError::new("PLUGIN_STALE", "插件视图实例已过期"));
                }
                if let Some(existing) = self.ui.get_shared_snapshot(
                    &ctx.workspace_root,
                    &action.identity.plugin_id,
                    &action.identity.view_id,
                ) && existing.identity.revision != action.identity.revision
                {
                    return Err(PluginError::new("PLUGIN_STALE", "插件视图版本已更新"));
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
                if view_decl.handler != Some(harnix_plugin::HandlerKind::Wasm)
                    || !self.runtimes.wasm
                {
                    return Err(PluginError::new(
                        "RUNTIME_UNAVAILABLE",
                        "此插件尚未接入视图动作处理器",
                    ));
                }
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
        if self.runtimes.declarative_ui {
            self.ui.catalog_changed(&catalog);
        }
        #[cfg(test)]
        self.store.check_fault(store::FaultPoint::BeforeBroadcast)?;
        if let Some(cb) = self.notify_catalog.read().unwrap().as_ref() {
            cb(canon_root, revision);
        }
        Ok(())
    }
}
