//! `harnixd` 侧 Agent 运行时托管与控制/事件流分发。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use harnix_agent::crypto::sha256_hex;
use harnix_agent::{
    AgentLspBridge, AgentRunRequest, AgentRuntime, AgentRuntimeConfig, BoxFuture, DataEgressMode,
    DegradePolicy, McpServerConfig, McpServerSnapshot, PatchBatchItem, SessionBranchAction,
};
use harnix_protocol::{
    AgentActiveGrant, AgentAuditExportReq, AgentAuditExportResp, AgentAuditVerifyReq,
    AgentAuditVerifyResp, AgentCancelReq, AgentCancelResp, AgentEventsSubReq,
    AgentGrantDecisionReq, AgentGrantDecisionResp, AgentPatchBatchDecisionReq,
    AgentPatchBatchDecisionResp, AgentPatchDecisionReq, AgentPatchDecisionResp,
    AgentPatchRebaseReq, AgentPatchRebaseResp, AgentPendingGrant, AgentPendingPatch,
    AgentProvenanceReq, AgentProvenanceResp, AgentProvenanceSummary, AgentRoleInfo,
    AgentRollbackReq, AgentRollbackResp, AgentRunReq, AgentRunResp, AgentShadowSnapshot,
    AgentStatusReq, AgentStatusResp, AgentStreamEvent, LspQueryReq, MuxStream, read_frame,
    write_frame,
};
use harnix_workspace::AgentConfig;
mod connections;
use tokio::sync::Mutex;

use crate::events::EventLog;
use crate::lsp::LspManager;

struct DaemonLspBridge {
    editor: Arc<LspManager>,
    disk: LspManager,
}

impl DaemonLspBridge {
    async fn inspect(
        &self,
        root: &Path,
        rel: &str,
        kind: &str,
        line: u32,
        column: u32,
    ) -> Result<String, String> {
        let lang = infer_language_from_path(rel).ok_or("文件类型没有配置语言服务")?;
        let resp = self
            .disk
            .inspect(&LspQueryReq {
                workspace_root: root.display().to_string(),
                file_path: rel.into(),
                language: lang.into(),
                kind: kind.into(),
                line,
                col_utf16: column,
                query: String::new(),
            })
            .await?;
        if kind == "hover" {
            if resp.hover_markdown.is_empty() {
                return Ok("当前位置没有悬停文档".into());
            }
            return Ok(bounded_report(resp.hover_markdown));
        }
        let mut rows = Vec::new();
        if kind == "diagnostics" {
            for d in resp.diagnostics {
                rows.push(format!(
                    "[{}] {rel}:{}:{} {} ({})",
                    d.severity,
                    d.line.saturating_add(1),
                    d.col_utf16.saturating_add(1),
                    d.message,
                    d.source
                ));
            }
            if rows.is_empty() {
                return Ok(format!(
                    "已检查磁盘文件 {rel}，本次语言服务未报告问题。仍需运行相关测试。"
                ));
            }
        } else {
            for loc in resp.locations {
                if let Some(path) = workspace_relative(root, &loc.file_path) {
                    rows.push(format!(
                        "{path}:{}:{}",
                        loc.line.saturating_add(1),
                        loc.col_utf16.saturating_add(1)
                    ));
                }
            }
            if rows.is_empty() {
                return Ok("工作区内未找到匹配位置".into());
            }
        }
        Ok(report_rows(rows))
    }
}

fn workspace_relative<'a>(root: &Path, path: &'a str) -> Option<&'a str> {
    let p = Path::new(path).strip_prefix(root).ok()?;
    if p.components()
        .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        p.to_str()
    } else {
        None
    }
}

fn report_rows(mut rows: Vec<String>) -> String {
    rows.sort();
    rows.dedup();
    if rows.len() > 80 {
        let total = rows.len();
        rows.truncate(80);
        rows.push(format!("共 {total} 条，仅显示前 80 条"));
    }
    bounded_report(rows.join("\n"))
}

fn bounded_report(mut result: String) -> String {
    if result.len() > 16384 {
        result.truncate(result.floor_char_boundary(16384));
        result.push_str("\n内容过长，已截断");
    }
    result
}

fn infer_language_from_path(rel_path: &str) -> Option<&'static str> {
    let lower = rel_path.trim().to_ascii_lowercase();
    if lower.ends_with(".rs") {
        Some("rust")
    } else if lower.ends_with(".go") {
        Some("go")
    } else if lower.ends_with(".ts")
        || lower.ends_with(".tsx")
        || lower.ends_with(".mts")
        || lower.ends_with(".cts")
        || lower.ends_with(".js")
        || lower.ends_with(".jsx")
        || lower.ends_with(".mjs")
        || lower.ends_with(".cjs")
    {
        Some("typescript")
    } else if lower.ends_with(".py") || lower.ends_with(".pyi") {
        Some("python")
    } else {
        None
    }
}

fn detect_workspace_languages(workspace_root: &Path) -> Vec<&'static str> {
    let mut langs = Vec::new();
    if workspace_root.join("Cargo.toml").is_file() {
        langs.push("rust");
    }
    if workspace_root.join("go.mod").is_file() {
        langs.push("go");
    }
    if workspace_root.join("package.json").is_file()
        || workspace_root.join("tsconfig.json").is_file()
    {
        langs.push("typescript");
    }
    if workspace_root.join("pyproject.toml").is_file()
        || workspace_root.join("requirements.txt").is_file()
    {
        langs.push("python");
    }
    if langs.is_empty() {
        langs.push("rust");
    }
    langs
}

impl AgentLspBridge for DaemonLspBridge {
    fn query_diagnostics<'a>(
        &'a self,
        workspace_root: &'a Path,
        rel_path: &'a str,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            if !rel_path.is_empty() {
                return self
                    .inspect(workspace_root, rel_path, "diagnostics", 0, 0)
                    .await;
            }
            let mut rows = Vec::new();
            let mut notes = Vec::new();
            for lang in detect_workspace_languages(workspace_root) {
                match self
                    .editor
                    .query(&LspQueryReq {
                        workspace_root: workspace_root.display().to_string(),
                        language: lang.into(),
                        kind: "diagnostics".into(),
                        ..Default::default()
                    })
                    .await
                {
                    Ok(resp) => {
                        if resp.indexing == Some(true) {
                            notes.push(format!("{lang} 正在建立索引"));
                        }
                        for d in resp.diagnostics {
                            if let Some(path) = workspace_relative(workspace_root, &d.file_path) {
                                rows.push(format!(
                                    "[{}] {path}:{}:{} {}",
                                    d.severity,
                                    d.line.saturating_add(1),
                                    d.col_utf16.saturating_add(1),
                                    d.message
                                ));
                            }
                        }
                    }
                    Err(e) => notes.push(format!("{lang} 无法查询 {e}")),
                }
            }
            let mut result =
                "仅为编辑器诊断缓存，可能不完整。传入 path 可检查指定磁盘文件。".to_string();
            for note in notes {
                result.push('\n');
                result.push_str(&note);
            }
            if rows.is_empty() {
                result.push_str("\n缓存中没有记录，无法确认项目是否通过检查。");
            } else {
                result.push('\n');
                result.push_str(&report_rows(rows));
            }
            Ok(result)
        })
    }

    fn navigate<'a>(
        &'a self,
        workspace_root: &'a Path,
        rel_path: &'a str,
        kind: &'a str,
        line: u32,
        column: u32,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            if matches!(kind, "incoming_calls" | "outgoing_calls") {
                let lang = infer_language_from_path(rel_path).ok_or("文件类型没有配置语言服务")?;
                let rows = self
                    .disk
                    .inspect_call_hierarchy(
                        &workspace_root.display().to_string(),
                        rel_path,
                        lang,
                        kind == "incoming_calls",
                        line,
                        column,
                    )
                    .await?;
                if rows.is_empty() {
                    return Ok("工作区内未找到调用关系".into());
                }
                return Ok(report_rows(rows));
            }
            self.inspect(workspace_root, rel_path, kind, line, column)
                .await
        })
    }

    fn query_symbols<'a>(
        &'a self,
        workspace_root: &'a Path,
        query: &'a str,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let ws_str = workspace_root.display().to_string();
            let langs = detect_workspace_languages(workspace_root);
            let mut lines = Vec::new();
            let mut last_note = None;

            for lang in langs {
                let symbols = match self
                    .disk
                    .inspect_workspace_symbols(&ws_str, lang, query)
                    .await
                {
                    Ok(list) if !list.is_empty() => Ok(list),
                    Ok(_) => self
                        .editor
                        .query(&LspQueryReq {
                            workspace_root: ws_str.clone(),
                            language: lang.to_string(),
                            kind: "workspace_symbol".to_string(),
                            file_path: String::new(),
                            line: 0,
                            col_utf16: 0,
                            query: query.to_string(),
                        })
                        .await
                        .map(|resp| resp.symbols)
                        .or_else(|_| Ok(Vec::new())),
                    Err(disk_err) => self
                        .editor
                        .query(&LspQueryReq {
                            workspace_root: ws_str.clone(),
                            language: lang.to_string(),
                            kind: "workspace_symbol".to_string(),
                            file_path: String::new(),
                            line: 0,
                            col_utf16: 0,
                            query: query.to_string(),
                        })
                        .await
                        .map(|resp| resp.symbols)
                        .map_err(|_| disk_err),
                };
                match symbols {
                    Ok(sym_list) => {
                        for sym in sym_list {
                            let loc = sym
                                .location
                                .as_ref()
                                .and_then(|l| {
                                    workspace_relative(workspace_root, &l.file_path).map(|p| {
                                        format!(
                                            "{p}:{}:{}",
                                            l.line.saturating_add(1),
                                            l.col_utf16.saturating_add(1)
                                        )
                                    })
                                })
                                .unwrap_or_default();
                            let container = if sym.container.is_empty() {
                                String::new()
                            } else {
                                format!(" ({})", sym.container)
                            };
                            lines.push(format!("[{}]{container} {} -> {loc}", sym.kind, sym.name));
                        }
                    }
                    Err(err) => {
                        last_note = Some(format!("{lang}: {err}"));
                    }
                }
            }

            if !lines.is_empty() {
                Ok(lines.into_iter().take(60).collect::<Vec<_>>().join("\n"))
            } else if let Some(note) = last_note {
                Ok(format!("LSP 暂未就绪或未找到符号（{note}）"))
            } else {
                Ok(format!("未找到匹配 `{query}` 的工作区符号"))
            }
        })
    }

    fn query_document_symbols<'a>(
        &'a self,
        workspace_root: &'a Path,
        rel_path: &'a str,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let lang = infer_language_from_path(rel_path).ok_or("文件类型没有配置语言服务")?;
            let ws_str = workspace_root.display().to_string();
            let text = self
                .disk
                .inspect_document_symbols(&ws_str, rel_path, lang)
                .await?;
            Ok(bounded_report(text))
        })
    }

    fn rename_symbol<'a>(
        &'a self,
        workspace_root: &'a Path,
        rel_path: &'a str,
        line: u32,
        column: u32,
        new_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<harnix_agent::AgentLspTextEdit>, String>> {
        Box::pin(async move {
            let lang = infer_language_from_path(rel_path).ok_or("文件类型没有配置语言服务")?;
            let ws_str = workspace_root.display().to_string();
            let edits = self
                .disk
                .inspect_rename(&ws_str, rel_path, lang, line, column, new_name)
                .await?;
            let mut out = Vec::with_capacity(edits.len());
            for e in edits {
                let rel = workspace_relative(workspace_root, &e.file_path)
                    .ok_or_else(|| format!("安全拦截：重命名目标 `{}` 越出工作区", e.file_path))?;
                out.push(harnix_agent::AgentLspTextEdit {
                    rel_path: rel.to_string(),
                    start_line: e.start_line,
                    start_col_utf16: e.start_col_utf16,
                    end_line: e.end_line,
                    end_col_utf16: e.end_col_utf16,
                    new_text: e.new_text,
                });
            }
            Ok(out)
        })
    }

    fn code_actions<'a>(
        &'a self,
        workspace_root: &'a Path,
        rel_path: &'a str,
        line: u32,
        column: u32,
    ) -> BoxFuture<'a, Result<Vec<harnix_agent::AgentLspCodeAction>, String>> {
        Box::pin(async move {
            let lang = infer_language_from_path(rel_path).ok_or("文件类型没有配置语言服务")?;
            let ws_str = workspace_root.display().to_string();
            let actions = self
                .disk
                .inspect_code_actions(&ws_str, rel_path, lang, line, column)
                .await?;
            let mut out = Vec::with_capacity(actions.len());
            for a in actions {
                let mut edits = Vec::with_capacity(a.edits.len());
                let mut safe = true;
                for e in a.edits {
                    let Some(rel) = workspace_relative(workspace_root, &e.file_path) else {
                        safe = false;
                        break;
                    };
                    edits.push(harnix_agent::AgentLspTextEdit {
                        rel_path: rel.to_string(),
                        start_line: e.start_line,
                        start_col_utf16: e.start_col_utf16,
                        end_line: e.end_line,
                        end_col_utf16: e.end_col_utf16,
                        new_text: e.new_text,
                    });
                }
                if safe && !edits.is_empty() {
                    out.push(harnix_agent::AgentLspCodeAction {
                        title: a.title,
                        kind: a.kind,
                        is_preferred: a.is_preferred,
                        edits,
                    });
                }
            }
            Ok(out)
        })
    }
}

/// 按工作区路径隔离管理的 Agent 运行时表。
struct CachedModelCatalog {
    fingerprint: String,
    fetched_at: std::time::Instant,
    results: Vec<harnix_agent::ProviderModelsResult>,
}

fn provider_catalog_fingerprint(
    agent_cfg: &AgentConfig,
    connections: &[harnix_workspace::config::ProviderConnectionConfig],
    creds: &harnix_agent::CredentialSnapshot,
) -> String {
    let mut fp_parts = vec![agent_cfg.egress_mode.clone()];
    for conn in connections {
        fp_parts.push(format!(
            "conn:{}:{}:{}:{}:{}",
            conn.id,
            conn.kind,
            conn.display_name,
            conn.base_url.as_deref().unwrap_or(""),
            conn.credential_base_url.as_deref().unwrap_or("")
        ));
        let (has, src) = harnix_agent::connection_credential_status(conn, creds);
        fp_parts.push(format!("cred:{}:{has}:{src}", conn.id));
        if let Some(saved) = creds.saved.get(&conn.id) {
            fp_parts.push(sha256_hex(saved.as_bytes()));
        }
    }
    for (env_key, env_value) in &creds.env {
        fp_parts.push(format!(
            "env:{env_key}:{}",
            sha256_hex(env_value.as_bytes())
        ));
    }
    sha256_hex(fp_parts.join("|").as_bytes())
}

pub struct AgentManager {
    runtime_dir: PathBuf,
    lsp_bridge: Arc<DaemonLspBridge>,
    workspaces: Mutex<HashMap<PathBuf, Arc<AgentRuntime>>>,
    model_catalog_cache: Mutex<Option<CachedModelCatalog>>,
    plugins: Option<Arc<crate::plugins::PluginHost>>,
}

impl AgentManager {
    pub fn new(runtime_dir: PathBuf, lsp: Arc<LspManager>) -> Self {
        Self::with_plugins(runtime_dir, lsp, None)
    }

    pub fn with_plugins(
        runtime_dir: PathBuf,
        lsp: Arc<LspManager>,
        plugins: Option<Arc<crate::plugins::PluginHost>>,
    ) -> Self {
        Self {
            runtime_dir,
            lsp_bridge: Arc::new(DaemonLspBridge {
                editor: lsp,
                disk: LspManager::disk_only(),
            }),
            workspaces: Mutex::new(HashMap::new()),
            model_catalog_cache: Mutex::new(None),
            plugins,
        }
    }

    /// 供 `get_or_open` 与 `get_or_open_fast` 共用的首次打开初始化：统一绑定 LSP 与工作区插件贡献来源。
    async fn open_runtime_at(
        &self,
        canon: &Path,
        runtime_cfg: AgentRuntimeConfig,
    ) -> Result<Arc<AgentRuntime>, String> {
        let ws_hash = &sha256_hex(canon.to_string_lossy().as_bytes())[..16];
        let state_dir = self.runtime_dir.join("agent-state").join(ws_hash);
        // 检查点独立存放在日志链之外目录，防尾部截断攻击（D67）
        let ckpt_path = self
            .runtime_dir
            .join("agent-checkpoints")
            .join(format!("{ws_hash}.ckpt.json"));

        let rt = AgentRuntime::open(canon.to_path_buf(), state_dir, ckpt_path, runtime_cfg)
            .map_err(|e| format!("初始化 Agent 运行时失败: {e}"))?;
        rt.set_lsp_bridge(self.lsp_bridge.clone()).await;
        if let Some(host) = &self.plugins {
            let source = Arc::new(crate::plugins::agent::WorkspaceSource::new(
                Arc::clone(host),
                canon.to_path_buf(),
            ));
            let _ = rt.set_contribution_source(source);
        }
        Ok(rt)
    }

    async fn resolve_provider_catalog(
        &self,
        creds: &harnix_agent::CredentialSnapshot,
        agent_cfg: &AgentConfig,
        connections: &[harnix_workspace::config::ProviderConnectionConfig],
        force_refresh: bool,
        allow_live_fetch: bool,
    ) -> Vec<harnix_agent::ProviderModelsResult> {
        let fingerprint = provider_catalog_fingerprint(agent_cfg, connections, creds);
        if !force_refresh {
            let cache = self.model_catalog_cache.lock().await;
            if let Some(entry) = cache.as_ref()
                && entry.fingerprint == fingerprint
                && (!allow_live_fetch
                    || entry.fetched_at.elapsed() < std::time::Duration::from_secs(300))
            {
                return entry.results.clone();
            }
        }
        if !allow_live_fetch {
            return harnix_agent::fallback_models_for_connections(connections, creds);
        }
        let egress_mode = DataEgressMode::parse_str(&agent_cfg.egress_mode).unwrap_or_default();
        let results =
            harnix_agent::fetch_models_for_connections(connections, creds, egress_mode).await;
        *self.model_catalog_cache.lock().await = Some(CachedModelCatalog {
            fingerprint,
            fetched_at: std::time::Instant::now(),
            results: results.clone(),
        });
        results
    }

    pub async fn get_or_open(&self, workspace_root: &str) -> Result<Arc<AgentRuntime>, String> {
        let root = PathBuf::from(workspace_root);
        if !root.is_dir() {
            return Err(format!("工作区目录不存在: {workspace_root}"));
        }
        let canon = root.canonicalize().unwrap_or(root);

        let state = self.load_agent_state(&canon);
        let catalog_results = self
            .resolve_provider_catalog(
                &state.credentials,
                &state.effective,
                &state.connections,
                false,
                false,
            )
            .await;
        let available_models: Vec<harnix_agent::DiscoveredModel> = catalog_results
            .iter()
            .flat_map(|r| r.models.iter().cloned())
            .collect();
        let mut runtime_cfg =
            connections::map_agent_config(&state.effective, &state.connections, &state.credentials);
        runtime_cfg.user_config_dir = state.user_dir;
        runtime_cfg.available_models = available_models;
        runtime_cfg.credential_error = state.config_error.clone();

        let mut guard = self.workspaces.lock().await;
        if let Some(rt) = guard.get(&canon) {
            rt.update_config(runtime_cfg).await;
            return Ok(Arc::clone(rt));
        }

        let rt = self.open_runtime_at(&canon, runtime_cfg).await?;
        guard.insert(canon, Arc::clone(&rt));
        Ok(rt)
    }

    /// 本地快路径：读会话列表/内容/状态时直接复用已打开实例，未打开时仅读本地配置初始化，
    /// 不发远端 GET /models 网络请求，避免切换历史会话时被外网接口卡住。
    pub async fn get_or_open_fast(
        &self,
        workspace_root: &str,
    ) -> Result<Arc<AgentRuntime>, String> {
        let root = PathBuf::from(workspace_root);
        if !root.is_dir() {
            return Err(format!("工作区目录不存在: {workspace_root}"));
        }
        let canon = root.canonicalize().unwrap_or(root);
        {
            let guard = self.workspaces.lock().await;
            if let Some(rt) = guard.get(&canon) {
                return Ok(Arc::clone(rt));
            }
        }
        let state = self.load_agent_state(&canon);
        let mut runtime_cfg =
            connections::map_agent_config(&state.effective, &state.connections, &state.credentials);
        runtime_cfg.user_config_dir = state.user_dir;
        runtime_cfg.credential_error = state.config_error.clone();

        let mut guard = self.workspaces.lock().await;
        if let Some(rt) = guard.get(&canon) {
            return Ok(Arc::clone(rt));
        }
        let rt = self.open_runtime_at(&canon, runtime_cfg).await?;
        guard.insert(canon, Arc::clone(&rt));
        Ok(rt)
    }

    pub async fn handle_run(
        &self,
        req: &AgentRunReq,
        events: &EventLog,
    ) -> Result<AgentRunResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        let egress_override = if req.egress_mode.trim().is_empty() {
            None
        } else {
            DataEgressMode::parse_str(&req.egress_mode)
        };
        let active_file =
            (!req.active_file.trim().is_empty()).then(|| PathBuf::from(&req.active_file));
        let run_req = AgentRunRequest {
            workspace_root: PathBuf::from(&req.workspace_root),
            prompt: req.prompt.clone(),
            role: req.role.clone(),
            active_file,
            provider_override: (!req.provider_override.trim().is_empty())
                .then(|| req.provider_override.clone()),
            model_override: (!req.model_override.trim().is_empty())
                .then(|| req.model_override.clone()),
            base_url_override: (!req.base_url_override.trim().is_empty())
                .then(|| req.base_url_override.clone()),
            api_key_override: (!req.api_key_override.trim().is_empty())
                .then(|| req.api_key_override.clone()),
            egress_mode_override: egress_override,
            extra_instruction_files: Vec::new(),
            implementer_model: (!req.implementer_model.trim().is_empty())
                .then(|| req.implementer_model.clone()),
            enable_package_proxy: req.enable_package_proxy,
            proxy_offline_only: req.proxy_offline_only,
            image_paths: Vec::new(),
            inline_images: Vec::new(),
        };

        events.record(
            "agent_run",
            &req.workspace_root,
            format!("启动 Agent 顾问任务 (role={})", req.role),
        );

        match rt.run_advisor_task(run_req).await {
            Ok(prov) => Ok(AgentRunResp {
                ok: true,
                task_id: prov.task_id,
                status: prov.status,
                assistant_summary: prov.assistant_summary,
                role: prov.role,
                provider: prov.model_binding.provider,
                model: prov.model_binding.model,
                model_source_layer: prov.model_binding.source_layer,
                binding_warnings: prov.model_binding.warnings,
                loaded_instructions: prov.loaded_instructions,
                degradations: prov
                    .degradations
                    .into_iter()
                    .map(|d| format!("[{}] {}", d.capability, d.message))
                    .collect(),
                input_tokens: prov.total_input_tokens,
                output_tokens: prov.total_output_tokens,
                message: "任务执行完成".to_string(),
            }),
            Err(err) => Ok(AgentRunResp {
                ok: false,
                task_id: String::new(),
                status: "failed".to_string(),
                assistant_summary: String::new(),
                role: req.role.clone(),
                provider: req.provider_override.clone(),
                model: req.model_override.clone(),
                model_source_layer: String::new(),
                binding_warnings: Vec::new(),
                loaded_instructions: Vec::new(),
                degradations: Vec::new(),
                input_tokens: 0,
                output_tokens: 0,
                message: err,
            }),
        }
    }

    pub async fn handle_cancel(&self, req: &AgentCancelReq) -> Result<AgentCancelResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        if req.pause_after_step {
            let paused = rt.pause_task(&req.task_id).await;
            return Ok(AgentCancelResp {
                ok: paused,
                message: if paused {
                    "已请求安全暂停，当前步骤完成后停下等待继续".into()
                } else {
                    format!("未找到运行中任务 {}", req.task_id)
                },
            });
        }
        let cancelled = rt.cancel_task(&req.task_id).await;
        Ok(AgentCancelResp {
            ok: cancelled,
            message: if cancelled {
                "已请求停止，正在等待当前操作结束".into()
            } else {
                format!("未找到运行中任务 {}", req.task_id)
            },
        })
    }

    pub async fn handle_patch_decision(
        &self,
        req: &AgentPatchDecisionReq,
        events: &EventLog,
    ) -> Result<AgentPatchDecisionResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        match rt
            .decide_patch_with_hunks(
                &req.patch_id,
                req.approved,
                req.is_trusted_input,
                &req.approval_token,
                &req.dirty_files,
                &req.accepted_hunks,
            )
            .await
        {
            Ok((patch, snap)) => {
                let snap_id = snap.map(|s| s.id).unwrap_or_default();
                events.record(
                    "agent_patch_decision",
                    &req.workspace_root,
                    format!(
                        "补丁 {} -> {} (snap={})",
                        patch.patch_id, patch.status, snap_id
                    ),
                );
                Ok(AgentPatchDecisionResp {
                    ok: true,
                    patch_id: patch.patch_id,
                    status: patch.status,
                    snapshot_id: snap_id.clone(),
                    message: if req.approved {
                        format!("补丁已安全落地（回滚快照 {snap_id}）")
                    } else {
                        "已拒绝该补丁".to_string()
                    },
                })
            }
            Err(err) => Ok(AgentPatchDecisionResp {
                ok: false,
                patch_id: req.patch_id.clone(),
                status: "error".to_string(),
                snapshot_id: String::new(),
                message: err,
            }),
        }
    }

    pub async fn handle_patch_batch_decision(
        &self,
        req: &AgentPatchBatchDecisionReq,
        events: &EventLog,
    ) -> Result<AgentPatchBatchDecisionResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        let items: Vec<PatchBatchItem> = req
            .items
            .iter()
            .map(|it| PatchBatchItem {
                patch_id: it.patch_id.clone(),
                approval_token: it.approval_token.clone(),
                accepted_hunks: it.accepted_hunks.clone(),
            })
            .collect();
        match rt
            .decide_patches_batch(&items, req.approved, req.is_trusted_input, &req.dirty_files)
            .await
        {
            Ok((_, _, blocked)) if !blocked.is_empty() => Ok(AgentPatchBatchDecisionResp {
                ok: false,
                applied_patch_ids: Vec::new(),
                snapshot_id: String::new(),
                message: format!(
                    "批量应用已中止，未写入任何文件（冲突或未保存：{}）",
                    blocked.join(", ")
                ),
                conflicted_paths: blocked,
            }),
            Ok((updated, snap, _)) => {
                let ids: Vec<String> = updated.iter().map(|p| p.patch_id.clone()).collect();
                let snap_id = snap.map(|s| s.id).unwrap_or_default();
                events.record(
                    "agent_patch_batch_decision",
                    &req.workspace_root,
                    format!(
                        "批量补丁 {} 个 -> approved={} (snap={})",
                        ids.len(),
                        req.approved,
                        snap_id
                    ),
                );
                let message = if req.approved {
                    format!("已批量落地 {} 个补丁（回滚快照 {snap_id}）", ids.len())
                } else {
                    format!("已批量拒绝 {} 个补丁", ids.len())
                };
                Ok(AgentPatchBatchDecisionResp {
                    ok: true,
                    applied_patch_ids: ids,
                    snapshot_id: snap_id,
                    conflicted_paths: Vec::new(),
                    message,
                })
            }
            Err(err) => Ok(AgentPatchBatchDecisionResp {
                ok: false,
                applied_patch_ids: Vec::new(),
                snapshot_id: String::new(),
                conflicted_paths: Vec::new(),
                message: err,
            }),
        }
    }

    pub async fn handle_patch_rebase(
        &self,
        req: &AgentPatchRebaseReq,
        events: &EventLog,
    ) -> Result<AgentPatchRebaseResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        match rt
            .rebase_pending_patch(&req.patch_id, req.is_trusted_input)
            .await
        {
            Ok(patch) => {
                events.record(
                    "agent_patch_rebase",
                    &req.workspace_root,
                    format!("补丁 {} 三方合并刷新 -> {}", patch.patch_id, patch.status),
                );
                let message = if patch.status == "reverted" {
                    format!("合并后与当前磁盘一致，补丁已抵消（{}）", patch.rel_path)
                } else {
                    format!("已完成三方合并并刷新审阅令牌（{}）", patch.rel_path)
                };
                Ok(AgentPatchRebaseResp {
                    ok: true,
                    patch_id: patch.patch_id,
                    status: patch.status,
                    message,
                })
            }
            Err(err) => Ok(AgentPatchRebaseResp {
                ok: false,
                patch_id: req.patch_id.clone(),
                status: "conflict".to_string(),
                message: err,
            }),
        }
    }

    pub async fn handle_grant_decision(
        &self,
        req: &AgentGrantDecisionReq,
        events: &EventLog,
    ) -> Result<AgentGrantDecisionResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        match rt
            .decide_grant(
                &req.request_id,
                req.approved,
                req.is_trusted_input,
                &req.approval_token,
            )
            .await
        {
            Ok((pending, grant)) => {
                let grant_id = grant.map(|g| g.grant_id).unwrap_or_default();
                events.record(
                    "agent_grant_decision",
                    &req.workspace_root,
                    format!(
                        "授权申请 {} -> {} ({})",
                        pending.request_id, pending.status, grant_id
                    ),
                );
                Ok(AgentGrantDecisionResp {
                    ok: true,
                    request_id: pending.request_id,
                    grant_id,
                    status: pending.status,
                    message: "授权审批已处理".to_string(),
                })
            }
            Err(err) => Ok(AgentGrantDecisionResp {
                ok: false,
                request_id: req.request_id.clone(),
                grant_id: String::new(),
                status: "error".to_string(),
                message: err,
            }),
        }
    }

    pub async fn handle_status(&self, req: &AgentStatusReq) -> Result<AgentStatusResp, String> {
        let rt = self.get_or_open_fast(&req.workspace_root).await?;
        let snap = rt.status_snapshot().await;
        Ok(AgentStatusResp {
            active_task_id: snap.active_task_id.unwrap_or_default(),
            active_task_status: snap.active_task_status,
            roles: snap
                .roles
                .into_iter()
                .map(|r| AgentRoleInfo {
                    name: r.name,
                    title: r.title,
                    description: r.description,
                    source: r.source,
                })
                .collect(),
            pending_patches: snap
                .pending_patches
                .into_iter()
                .map(|p| {
                    let conflict = rt.patch_disk_conflict(&p);
                    AgentPendingPatch {
                        patch_id: p.patch_id,
                        task_id: p.task_id,
                        rel_path: p.rel_path,
                        summary: p.summary,
                        unified_diff: p.unified_diff,
                        human_exec_trigger_warning: p
                            .human_exec_trigger_warning
                            .unwrap_or_default(),
                        approval_token: p.approval_token,
                        status: p.status,
                        disk_conflicted: conflict.is_some(),
                        conflict_reason: conflict.unwrap_or_default(),
                    }
                })
                .collect(),
            pending_grants: snap
                .pending_grants
                .into_iter()
                .map(|g| AgentPendingGrant {
                    request_id: g.request_id,
                    task_id: g.task_id,
                    profile: g.profile.as_str().to_string(),
                    reason: g.reason,
                    command_preview: g.command_preview,
                    approval_token: g.approval_token,
                    status: g.status,
                })
                .collect(),
            active_grants: snap
                .active_grants
                .into_iter()
                .map(|g| AgentActiveGrant {
                    grant_id: g.grant_id,
                    profile: g.profile.as_str().to_string(),
                    scope: g.scope,
                    revoked: g.revoked,
                })
                .collect(),
            snapshots: snap
                .snapshots
                .into_iter()
                .map(|s| AgentShadowSnapshot {
                    id: s.id,
                    label: s.label,
                    created_ms: s.created_ms,
                    git_commit: s.git_commit,
                })
                .collect(),
            audit_head_seq: snap.audit_head_seq,
            audit_head_hash: snap.audit_head_hash,
            audit_ok: snap.audit_ok,
            pending_questions: snap
                .pending_questions
                .into_iter()
                .map(|q| harnix_protocol::AgentPendingQuestionProto {
                    question_id: q.question_id,
                    task_id: q.task_id,
                    session_id: q.session_id,
                    question: q.question,
                    options: q.options,
                    allow_multiple: q.allow_multiple,
                    created_ms: q.created_ms,
                })
                .collect(),
            background_procs: snap
                .background_procs
                .into_iter()
                .map(|p| harnix_protocol::AgentBgProcProto {
                    bg_id: p.bg_id,
                    command_preview: p.command_preview,
                    backend_name: p.backend_name,
                    pid: p.pid,
                    running: p.running,
                    exit_code: p.exit_code.unwrap_or(0),
                    has_exit_code: p.exit_code.is_some(),
                    elapsed_ms: p.elapsed_ms,
                    total_bytes: p.total_bytes,
                })
                .collect(),
            custom_commands: snap
                .custom_commands
                .into_iter()
                .map(|c| harnix_protocol::AgentCustomCommandProto {
                    name: c.name,
                    description: c.description,
                    template: c.template,
                    source_path: c.source_path,
                })
                .collect(),
            memory_summary: snap.memory_summary,
            code_index_summary: snap.code_index_summary,
            active_tasks: snap
                .active_tasks
                .into_iter()
                .map(|t| harnix_protocol::AgentActiveTaskProto {
                    task_id: t.task_id,
                    session_id: t.session_id,
                    title: t.title,
                    mode: t.mode,
                    role: t.role,
                    status: t.status,
                    current_step: t.current_step,
                    active_tool: t.active_tool,
                    started_ms: t.started_ms,
                })
                .collect(),
        })
    }

    pub(crate) async fn handle_git_draft(
        &self,
        req: &harnix_protocol::AgentGitDraftReq,
    ) -> Result<harnix_protocol::AgentGitDraftResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        let egress = if req.egress_mode_override.trim().is_empty() {
            None
        } else {
            DataEgressMode::parse_str(&req.egress_mode_override)
        };
        match rt
            .generate_git_draft(
                Some(req.provider_override.trim()),
                Some(req.model_override.trim()),
                None,
                None,
                egress,
            )
            .await
        {
            Ok(draft) => Ok(harnix_protocol::AgentGitDraftResp {
                ok: true,
                commit_message: draft.commit_message,
                pr_title: draft.pr_title,
                pr_body: draft.pr_body,
                suggest_signoff: draft.suggest_signoff,
                changed_summary: draft.changed_summary,
                message: "已生成提交与 PR 草案，请人工核对后手动提交".to_string(),
            }),
            Err(err) => Ok(harnix_protocol::AgentGitDraftResp {
                ok: false,
                commit_message: String::new(),
                pr_title: String::new(),
                pr_body: String::new(),
                suggest_signoff: false,
                changed_summary: String::new(),
                message: err,
            }),
        }
    }

    pub(crate) async fn handle_inline_edit(
        &self,
        req: &harnix_protocol::AgentInlineEditReq,
    ) -> Result<harnix_protocol::AgentInlineEditResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        let egress = if req.egress_mode_override.trim().is_empty() {
            None
        } else {
            DataEgressMode::parse_str(&req.egress_mode_override)
        };
        match rt
            .run_inline_edit(
                &req.file_path,
                &req.selected_text,
                &req.prefix_context,
                &req.suffix_context,
                &req.instruction,
                Some(req.provider_override.trim()),
                Some(req.model_override.trim()),
                None,
                None,
                egress,
            )
            .await
        {
            Ok(res) => Ok(harnix_protocol::AgentInlineEditResp {
                ok: true,
                replacement: res.replacement,
                unified_diff: res.unified_diff,
                message: "已生成内联改写建议，请核对后决定是否接受".to_string(),
                provider: res.provider,
                model: res.model,
                input_tokens: res.input_tokens,
                output_tokens: res.output_tokens,
            }),
            Err(err) => Ok(harnix_protocol::AgentInlineEditResp {
                ok: false,
                replacement: String::new(),
                unified_diff: String::new(),
                message: err,
                provider: String::new(),
                model: String::new(),
                input_tokens: 0,
                output_tokens: 0,
            }),
        }
    }

    pub(crate) async fn handle_bg_proc_stop(
        &self,
        req: &harnix_protocol::AgentBgProcStopReq,
        events: &EventLog,
    ) -> Result<harnix_protocol::AgentBgProcStopResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        match rt.stop_background_proc(&req.bg_id).await {
            Ok(msg) => {
                events.record(
                    "agent_bg_proc_stop",
                    &req.workspace_root,
                    format!("停止后台进程 {}", req.bg_id),
                );
                Ok(harnix_protocol::AgentBgProcStopResp {
                    ok: true,
                    message: msg,
                })
            }
            Err(err) => Ok(harnix_protocol::AgentBgProcStopResp {
                ok: false,
                message: err,
            }),
        }
    }

    pub(crate) async fn handle_steer(
        &self,
        req: &harnix_protocol::AgentSteerReq,
        events: &EventLog,
    ) -> Result<harnix_protocol::AgentSteerResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        match rt.steer_task(&req.task_id, &req.message).await {
            Ok(pending_count) => {
                events.record(
                    "agent_steer",
                    &req.workspace_root,
                    format!("插话 task={} pending={pending_count}", req.task_id),
                );
                Ok(harnix_protocol::AgentSteerResp {
                    ok: true,
                    pending_count: pending_count as u32,
                    message: format!("已排队插话指令（待注入 {pending_count} 条）"),
                })
            }
            Err(err) => Ok(harnix_protocol::AgentSteerResp {
                ok: false,
                pending_count: 0,
                message: err,
            }),
        }
    }

    pub(crate) async fn handle_question_answer(
        &self,
        req: &harnix_protocol::AgentQuestionAnswerReq,
        events: &EventLog,
    ) -> Result<harnix_protocol::AgentQuestionAnswerResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        let answer = harnix_agent::UserQuestionAnswer {
            selected_options: req.selected_options.clone(),
            free_text: req.free_text.clone(),
            skipped: req.skipped,
        };
        match rt.answer_user_question(&req.question_id, answer).await {
            Ok(()) => {
                events.record(
                    "agent_question_answer",
                    &req.workspace_root,
                    format!("回复澄清问题 {}", req.question_id),
                );
                Ok(harnix_protocol::AgentQuestionAnswerResp {
                    ok: true,
                    message: "已发送回复".to_string(),
                })
            }
            Err(err) => Ok(harnix_protocol::AgentQuestionAnswerResp {
                ok: false,
                message: err,
            }),
        }
    }

    pub async fn handle_audit_verify(
        &self,
        req: &AgentAuditVerifyReq,
    ) -> Result<AgentAuditVerifyResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        let rep = rt.verify_audit().await;
        Ok(AgentAuditVerifyResp {
            ok: rep.ok,
            entry_count: rep.entry_count,
            head_seq: rep.head_seq,
            head_hash: rep.head_hash,
            checkpoint_seq: rep.checkpoint_seq,
            summary: rep.summary,
        })
    }

    pub async fn handle_audit_export(
        &self,
        req: &AgentAuditExportReq,
    ) -> Result<AgentAuditExportResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        match rt
            .export_audit_jsonl(req.confirmed, &req.exporter, Path::new(&req.dest_path))
            .await
        {
            Ok(cnt) => Ok(AgentAuditExportResp {
                ok: true,
                exported_count: cnt,
                dest_path: req.dest_path.clone(),
                message: format!("已导出 {cnt} 条带水印脱敏审计记录"),
            }),
            Err(err) => Ok(AgentAuditExportResp {
                ok: false,
                exported_count: 0,
                dest_path: req.dest_path.clone(),
                message: err,
            }),
        }
    }

    pub async fn handle_provenance(
        &self,
        req: &AgentProvenanceReq,
    ) -> Result<AgentProvenanceResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        let list = rt
            .list_provenance()
            .map_err(|e| format!("读取任务溯源列表失败: {e}"))?;
        let entries = list
            .into_iter()
            .map(|p| AgentProvenanceSummary {
                task_id: p.task_id,
                role: p.role,
                provider: p.model_binding.provider,
                model: p.model_binding.model,
                status: p.status,
                prompt: p.prompt,
                created_ms: p.created_ms,
            })
            .collect();

        let detail_json = if req.task_id.trim().is_empty() {
            String::new()
        } else {
            let prov = rt
                .load_provenance(&req.task_id)
                .map_err(|e| format!("加载任务溯源详情失败: {e}"))?;
            serde_json::to_string_pretty(&prov).unwrap_or_default()
        };
        Ok(AgentProvenanceResp {
            entries,
            detail_json,
        })
    }

    pub async fn handle_rollback(
        &self,
        req: &AgentRollbackReq,
        events: &EventLog,
    ) -> Result<AgentRollbackResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        match rt
            .rollback_snapshot(&req.snapshot_id, req.is_trusted_input)
            .await
        {
            Ok(snap) => {
                events.record(
                    "agent_rollback",
                    &req.workspace_root,
                    format!("已回滚影子快照 {} ({})", snap.id, snap.git_commit),
                );
                Ok(AgentRollbackResp {
                    ok: true,
                    snapshot_id: snap.id,
                    message: "工作区已恢复至选定外部快照状态".to_string(),
                })
            }
            Err(err) => Ok(AgentRollbackResp {
                ok: false,
                snapshot_id: req.snapshot_id.clone(),
                message: err,
            }),
        }
    }

    pub async fn handle_session_list(
        &self,
        req: &harnix_protocol::AgentSessionListReq,
    ) -> Result<harnix_protocol::AgentSessionListResp, String> {
        let rt = self.get_or_open_fast(&req.workspace_root).await?;
        let sessions = rt
            .list_sessions()
            .map_err(|e| format!("读取会话列表失败: {e}"))?;
        Ok(harnix_protocol::AgentSessionListResp {
            sessions: sessions
                .into_iter()
                .map(|s| harnix_protocol::AgentSessionSummaryProto {
                    session_id: s.session_id,
                    title: s.title,
                    mode: s.mode.as_str().to_string(),
                    role: s.role,
                    provider: s.provider,
                    model: s.model,
                    status: s.status,
                    message_count: s.message_count as u32,
                    updated_ms: s.updated_ms,
                })
                .collect(),
        })
    }

    pub async fn handle_session_get(
        &self,
        req: &harnix_protocol::AgentSessionGetReq,
    ) -> Result<harnix_protocol::AgentSessionGetResp, String> {
        let rt = self.get_or_open_fast(&req.workspace_root).await?;
        let sid = req.session_id.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            rt.load_session(&sid)
                .map(|session| serde_json::to_string(&session).unwrap_or_default())
        })
        .await
        .map_err(|e| format!("读取会话任务失败: {e}"))?;
        match loaded {
            Ok(session_json) => Ok(harnix_protocol::AgentSessionGetResp {
                ok: true,
                session_json,
                message: "已加载会话".to_string(),
            }),
            Err(err) => Ok(harnix_protocol::AgentSessionGetResp {
                ok: false,
                session_json: String::new(),
                message: format!("加载会话失败: {err}"),
            }),
        }
    }

    fn build_session_turn_request(
        req: &harnix_protocol::AgentSessionTurnReq,
    ) -> Result<harnix_agent::SessionTurnRequest, String> {
        let mode = harnix_agent::ExecutionMode::parse_str(&req.mode)
            .unwrap_or(harnix_agent::ExecutionMode::Advisor);
        let egress_mode_override = if req.egress_mode_override.trim().is_empty() {
            None
        } else {
            Some(
                DataEgressMode::parse_str(&req.egress_mode_override)
                    .ok_or_else(|| format!("未知数据出境模式: {}", req.egress_mode_override))?,
            )
        };

        Ok(harnix_agent::SessionTurnRequest {
            workspace_root: std::path::PathBuf::from(&req.workspace_root),
            session_id: (!req.session_id.trim().is_empty()).then(|| req.session_id.clone()),
            prompt: req.prompt.clone(),
            mode,
            role: if req.role.trim().is_empty() {
                "implementer".to_string()
            } else {
                req.role.clone()
            },
            active_file: (!req.active_file.trim().is_empty())
                .then(|| std::path::PathBuf::from(&req.active_file)),
            provider_override: Some(req.provider_override.trim().to_string()),
            model_override: Some(req.model_override.trim().to_string()),
            base_url_override: None,
            api_key_override: None,
            egress_mode_override,
            extra_instruction_files: Vec::new(),
            dirty_files: req.dirty_files.clone(),
            implementer_model: None,
            enable_package_proxy: req.enable_package_proxy,
            proxy_offline_only: req.proxy_offline_only,
            image_paths: req.image_paths.clone(),
            inline_images: req
                .inline_images
                .iter()
                .map(|img| harnix_agent::InlineImage {
                    filename: img.filename.clone(),
                    mime: img.mime.clone(),
                    data: img.data.clone(),
                })
                .collect(),
            reasoning_effort_override: if req.reasoning_effort.trim().is_empty() {
                None
            } else {
                harnix_agent::ReasoningEffort::parse_str(&req.reasoning_effort)
            },
            ide_context: (!req.ide_context.trim().is_empty()).then(|| req.ide_context.clone()),
        })
    }

    pub(crate) async fn handle_session_turn(
        &self,
        req: &harnix_protocol::AgentSessionTurnReq,
        events: &EventLog,
        permit: Option<crate::access::Write>,
    ) -> Result<harnix_protocol::AgentSessionTurnResp, String> {
        if req.role.contains(':') {
            return Err("普通会话接口禁止凭角色字符串选中插件角色，请改用插件调用接口".to_string());
        }
        let rt = self.get_or_open(&req.workspace_root).await?;
        let turn_req = Self::build_session_turn_request(req)?;

        match rt.start_session_turn_with_guard(turn_req, permit).await {
            Ok((session_id, task_id)) => {
                events.record(
                    "agent_session_turn",
                    &req.workspace_root,
                    format!("提交对话轮次 session={session_id} task={task_id}"),
                );
                Ok(harnix_protocol::AgentSessionTurnResp {
                    ok: true,
                    session_id,
                    task_id,
                    status: "running".to_string(),
                    message: "任务已在后台启动".to_string(),
                })
            }
            Err(err) => Ok(harnix_protocol::AgentSessionTurnResp {
                ok: false,
                session_id: req.session_id.clone(),
                task_id: String::new(),
                status: "error".to_string(),
                message: err,
            }),
        }
    }

    /// 按当前活跃插件实例启动会话轮次，并将工作区写许可转交给后台任务。
    pub(crate) async fn handle_plugin_turn(
        &self,
        req: &harnix_protocol::PluginInvokeReq,
        events: &EventLog,
        permit: crate::access::Write,
    ) -> Result<harnix_protocol::AgentSessionTurnResp, crate::plugins::PluginError> {
        use crate::plugins::{
            PluginError,
            agent::{WorkspaceSource, target_to_contribution_key},
        };
        use harnix_agent::{ContributionKind, ContributionSource, PluginTurn};

        let host = self.plugins.as_ref().ok_or_else(|| {
            PluginError::new(
                "PLUGIN_HOST_UNAVAILABLE",
                "插件宿主不可用，无法执行插件调用",
            )
        })?;
        let canon = PathBuf::from(&req.workspace_root)
            .canonicalize()
            .map_err(|e| PluginError::new("INVALID_WORKSPACE", format!("工作区无效: {e}")))?;

        let mut base_turn = req.turn.as_deref().cloned().unwrap_or_default();
        if base_turn.workspace_root.trim().is_empty() {
            base_turn.workspace_root = canon.display().to_string();
        } else {
            let inner_canon = PathBuf::from(&base_turn.workspace_root)
                .canonicalize()
                .map_err(|e| {
                    PluginError::new("INVALID_WORKSPACE", format!("内部工作区路径无效: {e}"))
                })?;
            if inner_canon != canon {
                return Err(PluginError::new(
                    "WORKSPACE_MISMATCH",
                    "插件调用外层工作区与会话请求工作区不一致",
                ));
            }
        }

        if req.command.is_none() && req.role.is_none() {
            return Err(PluginError::new(
                "INVALID_REQUEST",
                "插件调用必须至少指定命令或角色之一",
            ));
        }
        if req.command.is_some() && !base_turn.prompt.trim().is_empty() {
            return Err(PluginError::new(
                "PROMPT_FORBIDDEN",
                "调用插件命令时禁止同时传入 prompt 正文，请使用 args",
            ));
        }

        let mut permit = permit;
        for target in req.command.iter().chain(req.role.iter()) {
            if let Some(i) = &target.instance {
                permit
                    .plugin_uses
                    .push(host.scopes().begin_use(&canon, &i.plugin_id)?);
            }
        }
        let source = WorkspaceSource::new(Arc::clone(host), canon.clone());
        let cmd_key = match req.command.as_ref() {
            Some(target) => {
                let key = target_to_contribution_key(&canon, target, ContributionKind::Command)?;
                source
                    .check_current(&key)
                    .map_err(|e| PluginError::new(e.code, e.message))?;
                Some(key)
            }
            None => None,
        };
        let role_key = match req.role.as_ref() {
            Some(target) => {
                let key = target_to_contribution_key(&canon, target, ContributionKind::Role)?;
                source
                    .check_current(&key)
                    .map_err(|e| PluginError::new(e.code, e.message))?;
                Some(key)
            }
            None => None,
        };

        let turn_req = Self::build_session_turn_request(&base_turn)
            .map_err(|m| PluginError::new("INVALID_TURN", m))?;
        let rt = self
            .get_or_open(&canon.display().to_string())
            .await
            .map_err(|m| PluginError::new("RUNTIME_OPEN_FAILED", m))?;

        let plugin_turn = PluginTurn {
            command: cmd_key,
            args: req.args.clone(),
            role: role_key,
        };

        let (session_id, task_id) = rt
            .start_plugin_turn_with_guard(turn_req, plugin_turn, permit)
            .await
            .map_err(|m| {
                let code = if m.contains("PLUGIN_STALE") || m.contains("重新选择角色") {
                    "PLUGIN_STALE"
                } else {
                    "PLUGIN_INVOKE_FAILED"
                };
                PluginError::new(code, m)
            })?;

        events.record(
            "plugin_session_turn",
            &canon.display().to_string(),
            format!("提交插件会话轮次 session={session_id} task={task_id}"),
        );
        Ok(harnix_protocol::AgentSessionTurnResp {
            ok: true,
            session_id,
            task_id,
            status: "running".to_string(),
            message: "插件任务已在后台启动".to_string(),
        })
    }

    pub async fn handle_provider_config(
        &self,
        req: &harnix_protocol::AgentProviderConfigReq,
    ) -> Result<harnix_protocol::AgentProviderConfigResp, String> {
        let ws_path = if req.workspace_root.trim().is_empty() {
            std::path::PathBuf::from(".")
        } else {
            std::path::PathBuf::from(&req.workspace_root)
        };
        let mut state = self.load_agent_state(&ws_path);

        if !state.config_error.is_empty() {
            if req.connection_delete {
                match self.apply_connection_delete(req).await {
                    Ok(msg) => {
                        state = self.load_agent_state(&ws_path);
                        if !state.config_error.is_empty() {
                            return Ok(connections::make_blocked_config_response(&state, &[]));
                        }
                        let catalog_results = self
                            .resolve_provider_catalog(
                                &state.credentials,
                                &state.effective,
                                &state.connections,
                                true,
                                false,
                            )
                            .await;
                        let mut resp =
                            connections::make_blocked_config_response(&state, &catalog_results);
                        resp.ok = true;
                        resp.config_error.clear();
                        resp.message = msg;
                        return Ok(resp);
                    }
                    Err(err) => {
                        let mut resp = connections::make_blocked_config_response(&state, &[]);
                        resp.message = err;
                        return Ok(resp);
                    }
                }
            }
            let catalog_results = self
                .resolve_provider_catalog(
                    &state.credentials,
                    &state.effective,
                    &state.connections,
                    false,
                    false,
                )
                .await;
            return Ok(connections::make_blocked_config_response(
                &state,
                &catalog_results,
            ));
        }

        let mut mutated = false;
        let mut status_msg = String::new();
        let mut operation_error = String::new();
        let mut did_connection_save = false;
        let mut did_connection_delete = false;
        let mut did_clear_key = false;

        if req.connection_delete {
            match self.apply_connection_delete(req).await {
                Ok(msg) => {
                    mutated = true;
                    did_connection_delete = true;
                    status_msg = msg;
                }
                Err(err) => operation_error = err,
            }
        } else if req.connection_save {
            match self.apply_connection_save(req).await {
                Ok(msg) => {
                    mutated = true;
                    did_connection_save = true;
                    status_msg = msg;
                }
                Err(err) => operation_error = err,
            }
        } else if req.clear_api_key {
            match self.apply_connection_clear_key(req).await {
                Ok(msg) => {
                    mutated = true;
                    did_clear_key = true;
                    status_msg = msg;
                }
                Err(err) => operation_error = err,
            }
        } else if req.save_roles {
            match self.apply_role_save(req).await {
                Ok(msg) => {
                    mutated = true;
                    status_msg = msg;
                }
                Err(err) => operation_error = err,
            }
        }

        if mutated {
            if did_connection_save || did_connection_delete || did_clear_key {
                *self.model_catalog_cache.lock().await = None;
            }
            state = self.load_agent_state(&ws_path);
            if !state.config_error.is_empty() {
                let catalog_results = self
                    .resolve_provider_catalog(
                        &state.credentials,
                        &state.effective,
                        &state.connections,
                        false,
                        false,
                    )
                    .await;
                return Ok(connections::make_blocked_config_response(
                    &state,
                    &catalog_results,
                ));
            }
        }

        let connection_changed = did_connection_save || did_connection_delete || did_clear_key;
        let force_catalog = req.refresh_models || connection_changed;
        let catalog_results = self
            .resolve_provider_catalog(
                &state.credentials,
                &state.effective,
                &state.connections,
                force_catalog,
                force_catalog,
            )
            .await;
        let flat_models: Vec<harnix_agent::DiscoveredModel> = catalog_results
            .iter()
            .flat_map(|r| r.models.iter().cloned())
            .collect();
        let available_models: Vec<harnix_protocol::AgentAvailableModelProto> = flat_models
            .iter()
            .map(|m| harnix_protocol::AgentAvailableModelProto {
                provider: m.provider.clone(),
                provider_name: m.provider_name.clone(),
                provider_kind: m.provider_kind.clone(),
                supports_reasoning_effort: m.supports_reasoning_effort,
                id: m.id.clone(),
                display_name: m.display_name.clone(),
                supports_vision: m.supports_vision,
                supports_reasoning: m.supports_reasoning,
                context_window: m.context_window,
                source: m.source.clone(),
            })
            .collect();
        let auto_resolved_label = harnix_agent::select_auto_model(
            &flat_models,
            &harnix_agent::AutoSelectionContext {
                role: &state.effective.default_role,
                ..Default::default()
            },
        )
        .map(|d| format!("{}/{}", d.provider, d.model))
        .unwrap_or_default();

        if mutated || req.refresh_models {
            let open_rts: Vec<(std::path::PathBuf, Arc<AgentRuntime>)> = self
                .workspaces
                .lock()
                .await
                .iter()
                .map(|(k, v)| (k.clone(), Arc::clone(v)))
                .collect();
            for (open_ws, rt) in open_rts {
                let st = self.load_agent_state(&open_ws);
                let mut refreshed_cfg =
                    connections::map_agent_config(&st.effective, &st.connections, &st.credentials);
                refreshed_cfg.user_config_dir = st.user_dir;
                refreshed_cfg.available_models = flat_models.clone();
                refreshed_cfg.credential_error = st.config_error;
                rt.update_config(refreshed_cfg).await;
            }
        }

        let connection_protos = connections::build_connection_protos(
            &state.connections,
            &state.credentials,
            &catalog_results,
            false,
        );
        let presets = connections::build_preset_protos();

        let mut rt_cfg =
            connections::map_agent_config(&state.effective, &state.connections, &state.credentials);
        rt_cfg.user_config_dir = state.user_dir.clone();
        rt_cfg.available_models = flat_models;
        rt_cfg.credential_error = state.config_error.clone();
        let roles = harnix_agent::build_role_routing_snapshot(&ws_path, &rt_cfg)
            .into_iter()
            .map(|entry| harnix_protocol::AgentRoleBindingProto {
                name: entry.role.name,
                title: entry.role.title,
                description: entry.role.description,
                source: entry.role.source,
                template_model: entry.role.default_model.unwrap_or_default(),
                configured_binding: entry.configured_binding,
                configured_fallbacks: entry.configured_fallbacks,
                effective_provider: entry.binding.provider,
                effective_model: entry.binding.model,
                source_layer: entry.binding.source_layer,
                warnings: entry.binding.warnings,
            })
            .collect();

        let message = if !operation_error.is_empty() {
            operation_error.clone()
        } else if !status_msg.is_empty() {
            status_msg
        } else if req.refresh_models {
            format!("已刷新可用模型列表（共 {} 个）", available_models.len())
        } else {
            format!(
                "已加载当前模型配置（{} 个连接，{} 个可用模型）",
                connection_protos.len(),
                available_models.len()
            )
        };
        Ok(harnix_protocol::AgentProviderConfigResp {
            ok: operation_error.is_empty(),
            default_provider: state.effective.default_provider.clone(),
            default_model: state.effective.default_model.clone(),
            base_url: state.effective.base_url.clone().unwrap_or_default(),
            egress_mode: state.effective.egress_mode.clone(),
            presets,
            message,
            roles,
            ignore_same_model_review_warning: state.effective.ignore_same_model_review_warning,
            require_verification_before_finish: state.effective.require_verification_before_finish,
            enable_project_hooks: state.effective.enable_project_hooks,
            reasoning_effort: state.effective.reasoning_effort.clone(),
            available_models,
            auto_resolved_label,
            connections: connection_protos,
            config_notices: state.notices.clone(),
            config_error: String::new(),
            config_warnings: state.config_warnings.clone(),
            config_errors: state.config_errors.clone(),
            max_budget_cents: state.effective.max_budget_cents,
            web_search_provider: state.effective.web_search_provider.clone(),
        })
    }

    pub async fn handle_session_delete(
        &self,
        req: &harnix_protocol::AgentSessionDeleteReq,
    ) -> Result<harnix_protocol::AgentSessionDeleteResp, String> {
        let rt = self.get_or_open_fast(&req.workspace_root).await?;
        match rt.delete_session(&req.session_id) {
            Ok(deleted) => Ok(harnix_protocol::AgentSessionDeleteResp {
                ok: deleted,
                message: if deleted {
                    format!("已删除会话 {}", req.session_id)
                } else {
                    format!("未找到会话 {}", req.session_id)
                },
            }),
            Err(err) => Ok(harnix_protocol::AgentSessionDeleteResp {
                ok: false,
                message: format!("删除会话失败: {err}"),
            }),
        }
    }

    pub async fn handle_mcp_list(
        &self,
        req: &harnix_protocol::AgentMcpListReq,
    ) -> Result<harnix_protocol::AgentMcpListResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        let servers = rt
            .mcp_list_servers()
            .await
            .into_iter()
            .map(map_mcp_snapshot_to_proto)
            .collect::<Vec<_>>();
        Ok(harnix_protocol::AgentMcpListResp {
            ok: true,
            message: format!("共发现 {} 个 MCP 服务配置", servers.len()),
            servers,
        })
    }

    pub async fn handle_mcp_upsert(
        &self,
        req: &harnix_protocol::AgentMcpUpsertReq,
        events: &EventLog,
    ) -> Result<harnix_protocol::AgentMcpUpsertResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        let mut env = BTreeMap::new();
        for pair in &req.env_pairs {
            if let Some((k, v)) = pair.split_once('=') {
                let key = k.trim();
                if !key.is_empty() {
                    env.insert(key.to_string(), v.to_string());
                }
            }
        }
        let mut headers = BTreeMap::new();
        for pair in &req.header_pairs {
            if let Some((k, v)) = pair.split_once('=') {
                let key = k.trim();
                if !key.is_empty() {
                    headers.insert(key.to_string(), v.to_string());
                }
            }
        }
        let cfg = McpServerConfig {
            name: req.name.clone(),
            scope: req.scope.clone(),
            transport: if req.transport.trim().is_empty() {
                "stdio".to_string()
            } else {
                req.transport.clone()
            },
            command: req.command.clone(),
            args: req.args.clone(),
            env,
            url: req.url.clone(),
            headers,
            capabilities: req.capabilities.clone(),
            allow_network: req.allow_network,
            enabled: req.enabled,
            timeout_ms: req.timeout_ms,
        };
        match rt.mcp_upsert_server(cfg).await {
            Ok(snap) => {
                events.record(
                    "agent_mcp_upsert",
                    &req.workspace_root,
                    format!("保存 MCP 服务 `{}` (status={})", snap.name, snap.status),
                );
                Ok(harnix_protocol::AgentMcpUpsertResp {
                    ok: true,
                    message: format!("已保存 MCP 服务 `{}`（状态: {}）", snap.name, snap.status),
                    server: Some(map_mcp_snapshot_to_proto(snap)),
                })
            }
            Err(err) => Ok(harnix_protocol::AgentMcpUpsertResp {
                ok: false,
                server: None,
                message: err,
            }),
        }
    }

    pub async fn handle_mcp_trust(
        &self,
        req: &harnix_protocol::AgentMcpTrustReq,
        events: &EventLog,
    ) -> Result<harnix_protocol::AgentMcpTrustResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        match rt
            .mcp_set_trust(&req.name, req.trusted, req.enabled, req.is_trusted_input)
            .await
        {
            Ok(snap) => {
                events.record(
                    "agent_mcp_trust",
                    &req.workspace_root,
                    format!(
                        "更新 MCP `{}` trusted={} enabled={} status={}",
                        snap.name, snap.trusted, snap.enabled, snap.status
                    ),
                );
                Ok(harnix_protocol::AgentMcpTrustResp {
                    ok: true,
                    message: format!(
                        "MCP `{}` 已更新为 {}（工具数 {}）",
                        snap.name,
                        snap.status,
                        snap.tools.len()
                    ),
                    server: Some(map_mcp_snapshot_to_proto(snap)),
                })
            }
            Err(err) => Ok(harnix_protocol::AgentMcpTrustResp {
                ok: false,
                server: None,
                message: err,
            }),
        }
    }

    pub async fn handle_mcp_delete(
        &self,
        req: &harnix_protocol::AgentMcpDeleteReq,
        events: &EventLog,
    ) -> Result<harnix_protocol::AgentMcpDeleteResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        match rt.mcp_delete_server(&req.scope, &req.name).await {
            Ok(deleted) => {
                if deleted {
                    events.record(
                        "agent_mcp_delete",
                        &req.workspace_root,
                        format!("删除 MCP 服务 `{}` (scope={})", req.name, req.scope),
                    );
                }
                Ok(harnix_protocol::AgentMcpDeleteResp {
                    ok: deleted,
                    message: if deleted {
                        format!("已删除 MCP 服务 `{}`", req.name)
                    } else {
                        format!("未找到 MCP 服务 `{}`", req.name)
                    },
                })
            }
            Err(err) => Ok(harnix_protocol::AgentMcpDeleteResp {
                ok: false,
                message: err,
            }),
        }
    }

    pub async fn handle_mcp_resource_read(
        &self,
        req: &harnix_protocol::AgentMcpResourceReadReq,
    ) -> Result<harnix_protocol::AgentMcpResourceReadResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        match rt.mcp_read_resource(&req.server_name, &req.uri).await {
            Ok(content) => Ok(harnix_protocol::AgentMcpResourceReadResp {
                ok: true,
                content,
                message: "ok".to_string(),
            }),
            Err(err) => Ok(harnix_protocol::AgentMcpResourceReadResp {
                ok: false,
                content: String::new(),
                message: err,
            }),
        }
    }

    pub async fn handle_mcp_prompt_get(
        &self,
        req: &harnix_protocol::AgentMcpPromptGetReq,
    ) -> Result<harnix_protocol::AgentMcpPromptGetResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        let mut args = BTreeMap::new();
        for pair in &req.arg_pairs {
            if let Some((k, v)) = pair.split_once('=') {
                let key = k.trim();
                if !key.is_empty() {
                    args.insert(key.to_string(), v.to_string());
                }
            }
        }
        match rt
            .mcp_get_prompt(&req.server_name, &req.prompt_name, &args)
            .await
        {
            Ok(content) => Ok(harnix_protocol::AgentMcpPromptGetResp {
                ok: true,
                content,
                message: "ok".to_string(),
            }),
            Err(err) => Ok(harnix_protocol::AgentMcpPromptGetResp {
                ok: false,
                content: String::new(),
                message: err,
            }),
        }
    }

    pub async fn handle_session_compact(
        &self,
        req: &harnix_protocol::AgentSessionCompactReq,
        events: &EventLog,
    ) -> Result<harnix_protocol::AgentSessionCompactResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;

        let hint = (!req.focus_hint.trim().is_empty()).then_some(req.focus_hint.as_str());
        match rt.compact_session(&req.session_id, hint, None).await {
            Ok((_sess, state)) => {
                events.record(
                    "agent_session_compact",
                    &req.workspace_root,
                    format!(
                        "压缩会话 {} (mode={}, saved={}B)",
                        req.session_id, state.mode, state.saved_chars
                    ),
                );
                Ok(harnix_protocol::AgentSessionCompactResp {
                    ok: true,
                    session_id: req.session_id.clone(),
                    mode: state.mode,
                    saved_chars: state.saved_chars as u64,
                    summary: state.summary,
                    message: "已完成结构化压缩".to_string(),
                })
            }
            Err(err) => Ok(harnix_protocol::AgentSessionCompactResp {
                ok: false,
                session_id: req.session_id.clone(),
                mode: String::new(),
                saved_chars: 0,
                summary: String::new(),
                message: err,
            }),
        }
    }

    pub async fn handle_session_search(
        &self,
        req: &harnix_protocol::AgentSessionSearchReq,
    ) -> Result<harnix_protocol::AgentSessionSearchResp, String> {
        let rt = self.get_or_open_fast(&req.workspace_root).await?;
        match rt.search_sessions(&req.query) {
            Ok(hits) => {
                let proto_hits = hits
                    .into_iter()
                    .map(|h| harnix_protocol::AgentSessionSearchHitProto {
                        session_id: h.session_id,
                        title: h.title,
                        mode: h.mode.as_str().to_string(),
                        role: h.role,
                        provider: h.provider,
                        model: h.model,
                        status: h.status,
                        message_count: h.message_count as u32,
                        updated_ms: h.updated_ms,
                        matched_snippet: h.matched_snippet,
                        matched_in: h.matched_in,
                    })
                    .collect::<Vec<_>>();
                Ok(harnix_protocol::AgentSessionSearchResp {
                    ok: true,
                    message: format!("共命中 {} 条会话", proto_hits.len()),
                    hits: proto_hits,
                })
            }
            Err(err) => Ok(harnix_protocol::AgentSessionSearchResp {
                ok: false,
                hits: Vec::new(),
                message: format!("检索会话失败: {err}"),
            }),
        }
    }

    pub async fn handle_session_branch(
        &self,
        req: &harnix_protocol::AgentSessionBranchReq,
        events: &EventLog,
    ) -> Result<harnix_protocol::AgentSessionBranchResp, String> {
        let Some(action) = SessionBranchAction::parse_str(&req.action) else {
            return Ok(harnix_protocol::AgentSessionBranchResp {
                ok: false,
                session_id: req.session_id.clone(),
                restored_snapshot_id: String::new(),
                session_json: String::new(),
                message: format!("未知会话操作 `{}`", req.action),
                pre_rewind_snapshot_id: String::new(),
                rewound_prompt: String::new(),
            });
        };
        let rt = self.get_or_open(&req.workspace_root).await?;
        match rt
            .branch_session(
                &req.session_id,
                req.target_message_index as usize,
                action,
                req.is_trusted_input,
                &req.dirty_files,
            )
            .await
        {
            Ok(res) => {
                let sess = res.session;
                let snap_str = res.restored_snapshot_id.unwrap_or_default();
                let pre_snap = res.pre_rewind_snapshot_id.unwrap_or_default();
                let rewound_prompt = res.rewound_prompt.unwrap_or_default();
                let sess_json = serde_json::to_string(&sess).unwrap_or_default();
                events.record(
                    "agent_session_branch",
                    &req.workspace_root,
                    format!(
                        "会话 {} 执行 {} -> {} (snap={})",
                        req.session_id,
                        action.as_str(),
                        sess.session_id,
                        snap_str
                    ),
                );
                Ok(harnix_protocol::AgentSessionBranchResp {
                    ok: true,
                    session_id: sess.session_id,
                    restored_snapshot_id: snap_str,
                    session_json: sess_json,
                    message: match action {
                        SessionBranchAction::Fork => "已从该节点分叉创建新会话".to_string(),
                        SessionBranchAction::RewindConversation => {
                            "已将对话回退至该节点，原提问已填入输入框草稿".to_string()
                        }
                        SessionBranchAction::RestoreCodeOnly => {
                            "已恢复至该节点写前代码快照（已保留回退前备份，可用 /undo 撤销）"
                                .to_string()
                        }
                        SessionBranchAction::RewindBoth => {
                            "已同时回退对话与文件并回填原提问（可用 /undo 撤销本次回退）"
                                .to_string()
                        }
                    },
                    pre_rewind_snapshot_id: pre_snap,
                    rewound_prompt,
                })
            }
            Err(err) => Ok(harnix_protocol::AgentSessionBranchResp {
                ok: false,
                session_id: req.session_id.clone(),
                restored_snapshot_id: String::new(),
                session_json: String::new(),
                message: err,
                pre_rewind_snapshot_id: String::new(),
                rewound_prompt: String::new(),
            }),
        }
    }

    pub async fn shutdown_all(&self) {
        self.lsp_bridge.disk.shutdown_all().await;
        let runtimes: Vec<Arc<AgentRuntime>> =
            self.workspaces.lock().await.values().cloned().collect();
        for rt in runtimes {
            rt.shutdown().await;
        }
    }
}

/// 处理 `StreamKind::AgentEvents = 4` 流式推送，采用单拥有者 `tokio::select!` 避免读写分离死锁。
pub async fn handle_agent_events_stream(
    mut stream: MuxStream,
    mgr: Arc<AgentManager>,
    mut rbuf: Vec<u8>,
    mut wbuf: Vec<u8>,
) {
    let sub: AgentEventsSubReq = match read_frame(&mut stream, &mut rbuf).await {
        Ok(Some(r)) => r,
        _ => return,
    };

    let rt = match mgr.get_or_open(&sub.workspace_root).await {
        Ok(r) => r,
        Err(msg) => {
            let ev = AgentStreamEvent {
                task_id: String::new(),
                kind: "error".to_string(),
                delta: msg,
                detail_json: String::new(),
                timestamp_ms: 0,
            };
            let _ = write_frame(&mut stream, &ev, &mut wbuf).await;
            return;
        }
    };

    let mut rx = rt.subscribe();
    let ready = AgentStreamEvent {
        task_id: String::new(),
        kind: "subscribed".to_string(),
        delta: "Agent 事件流已就绪".to_string(),
        detail_json: String::new(),
        timestamp_ms: 0,
    };
    if write_frame(&mut stream, &ready, &mut wbuf).await.is_err() {
        return;
    }

    loop {
        tokio::select! {
            ev_res = rx.recv() => {
                match ev_res {
                    Ok(ev) => {
                        let frame = AgentStreamEvent {
                            task_id: ev.task_id,
                            kind: ev.kind,
                            delta: ev.delta,
                            detail_json: ev.detail_json,
                            timestamp_ms: ev.timestamp_ms,
                        };
                        if write_frame(&mut stream, &frame, &mut wbuf).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            inbound = read_frame::<_, AgentEventsSubReq>(&mut stream, &mut rbuf) => {
                match inbound {
                    Ok(None) | Err(_) => break,
                    Ok(Some(_)) => {}
                }
            }
        }
    }
}

fn map_mcp_snapshot_to_proto(snap: McpServerSnapshot) -> harnix_protocol::AgentMcpServerInfo {
    harnix_protocol::AgentMcpServerInfo {
        name: snap.name,
        scope: snap.scope,
        command_preview: snap.command_preview,
        env_keys: snap.env_keys,
        capabilities: snap.capabilities,
        allow_network: snap.allow_network,
        enabled: snap.enabled,
        trusted: snap.trusted,
        status: snap.status,
        fingerprint: snap.fingerprint,
        consecutive_failures: snap.consecutive_failures,
        last_error: snap.last_error.unwrap_or_default(),
        tools: snap
            .tools
            .into_iter()
            .map(|t| harnix_protocol::AgentMcpToolInfo {
                name: t.name,
                namespaced_name: t.namespaced_name,
                description: t.description,
                input_schema_json: t.input_schema_json,
            })
            .collect(),
        transport: snap.transport,
        url: snap.url,
        resources: snap
            .resources
            .into_iter()
            .map(|r| harnix_protocol::AgentMcpResourceInfo {
                uri: r.uri,
                name: r.name,
                description: r.description,
                mime_type: r.mime_type,
            })
            .collect(),
        resource_templates: snap
            .resource_templates
            .into_iter()
            .map(|t| harnix_protocol::AgentMcpResourceTemplateInfo {
                uri_template: t.uri_template,
                name: t.name,
                description: t.description,
                mime_type: t.mime_type,
            })
            .collect(),
        prompts: snap
            .prompts
            .into_iter()
            .map(|p| harnix_protocol::AgentMcpPromptInfo {
                name: p.name,
                description: p.description,
                arguments: p
                    .arguments
                    .into_iter()
                    .map(|a| harnix_protocol::AgentMcpPromptArgInfo {
                        name: a.name,
                        description: a.description,
                        required: a.required,
                    })
                    .collect(),
            })
            .collect(),
        recent_logs: snap.recent_logs,
    }
}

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
    pub output_schema: Option<serde_json::Value>,
    pub max_budget_usd: Option<f64>,
    pub max_total_tokens: Option<u64>,
}

/// 在无头进程中拉起真实 `LspManager` 与 `AgentManager` 执行一次完整任务并输出 `TaskProvenance`。
pub async fn run_headless_agent_task(
    opts: HeadlessAgentRunOptions,
) -> Result<harnix_agent::TaskProvenance, String> {
    let mut api_key_override = opts
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|var| std::env::var(var).ok())
        .filter(|v| !v.trim().is_empty());

    if api_key_override.is_none()
        && opts.use_saved_credentials
        && let Ok(default_rt) = harnix_protocol::default_runtime_dir()
        && let Some(user_dir) = default_rt.parent()
    {
        let cred_path = user_dir.join("credentials.json");
        let resolved = harnix_agent::resolve_api_key(&opts.provider, "", Some(&cred_path));
        if !resolved.api_key.trim().is_empty() {
            api_key_override = Some(resolved.api_key);
        }
    }

    let lsp = Arc::new(LspManager::new());
    // 无头模式只读已明确启用且核验通过的记录，绝不安装或申请授权；状态不明时拒绝插件角色
    let plugin_home = match harnix_protocol::default_runtime_dir() {
        Ok(def_rt) if def_rt == opts.runtime_dir => {
            crate::plugins::store::default_plugin_home().ok()
        }
        _ => Some(opts.runtime_dir.join("plugin-home")),
    };
    let plugins_host = plugin_home
        .filter(|home| home.join(harnix_plugin::LOCK_FILE).is_file())
        .and_then(|home| crate::plugins::PluginHost::open(&home).ok())
        .filter(|host| !host.store().is_lock_corrupt())
        .map(Arc::new);
    if opts.role.contains(':') {
        return Err(
            "无头任务拒绝未经显式实例核对的插件角色调用（不自动安装、不自动授权）".to_string(),
        );
    }
    let mgr = AgentManager::with_plugins(opts.runtime_dir, Arc::clone(&lsp), plugins_host);
    let ws_str = opts.workspace_root.display().to_string();
    let rt = mgr.get_or_open(&ws_str).await?;
    let headless_kind = if harnix_agent::find_preset(&opts.provider).is_some() {
        opts.provider.trim().to_ascii_lowercase()
    } else {
        "custom".to_string()
    };
    let mut headless_conn = harnix_workspace::config::ProviderConnectionConfig {
        id: "headless".to_string(),
        kind: headless_kind,
        display_name: "Headless".to_string(),
        base_url: opts
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(harnix_agent::normalize_base_url),
        credential_base_url: None,
    };
    let mut creds = harnix_agent::CredentialSnapshot::default();
    if let Some(key) = api_key_override.take().filter(|k| !k.trim().is_empty()) {
        creds
            .saved
            .insert(headless_conn.id.clone(), key.trim().to_string());
        headless_conn.credential_base_url = Some(harnix_agent::effective_base_url(&headless_conn));
    }
    {
        let mut cfg = rt.config.lock().await;
        cfg.interactive_questions = false;
        if opts.require_verification {
            cfg.require_verification_before_finish = true;
        }
        cfg.provider_connections = vec![headless_conn];
        cfg.credentials = creds;
        cfg.egress_mode = opts.egress_mode;
        if opts.output_schema.is_some() {
            cfg.output_schema = opts.output_schema;
        }
        if opts.max_total_tokens.is_some() {
            cfg.budget.max_total_tokens = opts.max_total_tokens;
        }
        if opts.max_budget_usd.is_some() {
            cfg.budget.max_budget_usd = opts.max_budget_usd;
        }
    }

    let (session_id, task_id) = rt
        .start_session_turn(harnix_agent::SessionTurnRequest {
            workspace_root: opts.workspace_root.clone(),
            session_id: opts.session_id.filter(|s| !s.trim().is_empty()),
            prompt: opts.prompt,
            mode: opts.mode,
            role: if opts.role.trim().is_empty() {
                "implementer".to_string()
            } else {
                opts.role
            },
            active_file: None,
            provider_override: Some("headless".to_string()),
            model_override: Some(opts.model),
            base_url_override: None,
            api_key_override: None,
            egress_mode_override: Some(opts.egress_mode),
            extra_instruction_files: Vec::new(),
            dirty_files: Vec::new(),
            implementer_model: None,
            enable_package_proxy: false,
            proxy_offline_only: true,
            image_paths: opts.image_paths,
            inline_images: Vec::new(),
            reasoning_effort_override: None,
            ide_context: None,
        })
        .await?;

    let prov = loop {
        if let Ok(sess) = rt.load_session(&session_id)
            && sess.status != "running"
            && let Ok(p) = rt.load_provenance(&task_id)
        {
            break p;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    };

    if let Some(out_path) = opts.out_path {
        if let Some(parent) = out_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let encoded = serde_json::to_vec_pretty(&prov)
            .map_err(|e| format!("序列化 TaskProvenance 失败: {e}"))?;
        std::fs::write(&out_path, encoded)
            .map_err(|e| format!("写入评测结果 `{}` 失败: {e}", out_path.display()))?;
    }

    rt.shutdown().await;
    lsp.shutdown_all().await;
    Ok(prov)
}

mod provider_check;
