//! 工作区隔离的异步 LSP 客户端与监管器（FR-C6–C9 / D42 / D65 / NFR-P6）。

mod assistance;
mod inspect;
mod rename;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use harnix_protocol::{
    LspDiagnostic, LspDocSyncReq, LspDocSyncResp, LspEnsureReq, LspEnsureResp, LspLocation,
    LspQueryReq, LspQueryResp, LspSymbol, LspTextEdit,
};
use harnix_workspace::load_resolved_config;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex as AsyncMutex, oneshot, watch};
use url::Url;

const SENSITIVE_ENV_VARS: &[&str] = &[
    "HARNIX_TOKEN",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "AWS_SECRET_ACCESS_KEY",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LspLanguage {
    Rust,
    Go,
    TypeScript,
    Python,
}

impl LspLanguage {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "rust" | "rs" => Ok(Self::Rust),
            "go" | "golang" => Ok(Self::Go),
            "ts" | "tsx" | "mts" | "cts" | "typescript" | "js" | "jsx" | "mjs" | "cjs"
            | "javascript" => Ok(Self::TypeScript),
            "py" | "pyi" | "python" => Ok(Self::Python),
            other => Err(format!(
                "当前支持 Rust / Go / TS(JS) / Python，收到不支持语言: {other}"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Go => "go",
            Self::TypeScript => "typescript",
            Self::Python => "python",
        }
    }

    pub const fn language_id(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Go => "go",
            Self::TypeScript => "typescript",
            Self::Python => "python",
        }
    }

    pub fn language_id_for_path(self, path: &Path) -> &'static str {
        match self {
            Self::TypeScript => match path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("tsx") => "typescriptreact",
                Some("js" | "mjs" | "cjs") => "javascript",
                Some("jsx") => "javascriptreact",
                _ => "typescript",
            },
            other => other.language_id(),
        }
    }
}

#[derive(Debug, Clone)]
struct OpenDocState {
    file_path: String,
    version: i32,
    text: String,
}

#[derive(Debug, Clone)]
struct TrustPolicy {
    trusted: bool,
    build_scripts: bool,
    proc_macros: bool,
    request_timeout_ms: u64,
    server_bin: PathBuf,
}

type PendingRpcMap = AsyncMutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>;

struct LspInstance {
    workspace_root: PathBuf,
    language: LspLanguage,
    pid: u32,
    policy: TrustPolicy,
    next_id: AtomicU64,
    alive: AtomicBool,
    indexing: watch::Sender<Option<bool>>,
    inspection: Option<inspect::Channel>,
    stdin: AsyncMutex<Option<ChildStdin>>,
    child: AsyncMutex<Option<Child>>,
    pending: Arc<PendingRpcMap>,
    diagnostics: Arc<AsyncMutex<HashMap<String, Vec<LspDiagnostic>>>>,
    raw_diagnostics: Arc<AsyncMutex<HashMap<String, Vec<Value>>>>,
    open_docs: AsyncMutex<HashMap<String, OpenDocState>>,
}

impl LspInstance {
    async fn send_raw_json(&self, msg: &Value) -> Result<(), String> {
        let body = serde_json::to_vec(msg).map_err(|e| format!("序列化 LSP 消息失败: {e}"))?;
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        let mut guard = self.stdin.lock().await;
        let Some(stdin) = guard.as_mut() else {
            return Err("LSP stdin 已关闭".to_string());
        };
        stdin
            .write_all(header.as_bytes())
            .await
            .map_err(|e| format!("写 LSP header 失败: {e}"))?;
        stdin
            .write_all(&body)
            .await
            .map_err(|e| format!("写 LSP body 失败: {e}"))?;
        stdin
            .flush()
            .await
            .map_err(|e| format!("flush LSP 失败: {e}"))?;
        Ok(())
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.send_raw_json(&msg).await
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err("LSP 进程未存活".to_string());
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = self.send_raw_json(&msg).await {
            self.pending.lock().await.remove(&id);
            return Err(err);
        }

        let timeout = Duration::from_millis(self.policy.request_timeout_ms.max(500));
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err("LSP 响应通道提前关闭".to_string()),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(format!(
                    "LSP 请求 {method} 超时 ({}ms)",
                    timeout.as_millis()
                ))
            }
        }
    }

    async fn shutdown_clean(&self) {
        if self.alive.load(Ordering::SeqCst) {
            let _ = tokio::time::timeout(
                Duration::from_millis(250),
                self.request("shutdown", Value::Null),
            )
            .await;
            let _ = self.notify("exit", Value::Null).await;
        }
        self.alive.store(false, Ordering::SeqCst);
        if let Some(stdin) = self.stdin.lock().await.take() {
            drop(stdin);
        }
        if let Some(mut child) = self.child.lock().await.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
}

/// 工作区级 LSP 实例管理器。
pub struct LspManager {
    disk_only: bool,
    instances: AsyncMutex<HashMap<(PathBuf, LspLanguage), Arc<LspInstance>>>,
    restarts: AsyncMutex<HashMap<(PathBuf, LspLanguage), Arc<AtomicU32>>>,
}

impl Default for LspManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LspManager {
    pub fn new() -> Self {
        Self {
            disk_only: false,
            instances: AsyncMutex::new(HashMap::new()),
            restarts: AsyncMutex::new(HashMap::new()),
        }
    }

    /// 确认指定工作区与语言的 LSP 存活；若崩溃或信任配置改变则自动重启并重放打开文档。
    pub async fn ensure(&self, req: &LspEnsureReq) -> Result<LspEnsureResp, String> {
        let lang = LspLanguage::parse(&req.language)?;
        let (instance, _restarted, restart_count) =
            self.ensure_instance(&req.workspace_root, lang).await?;
        Ok(LspEnsureResp {
            running: instance.alive.load(Ordering::SeqCst),
            pid: instance.pid,
            language: lang.as_str().to_string(),
            trusted: instance.policy.trusted,
            build_scripts_enabled: instance.policy.build_scripts,
            proc_macros_enabled: instance.policy.proc_macros,
            restarted_count: restart_count,
            message: format!(
                "{} 运行中 (pid={}, trusted={})",
                instance.policy.server_bin.display(),
                instance.pid,
                instance.policy.trusted
            ),
        })
    }

    /// 同步 `didOpen` / `didChange` / `didSave` / `didClose` 到工作区隔离的 LSP 实例。
    pub async fn doc_sync(&self, req: &LspDocSyncReq) -> Result<LspDocSyncResp, String> {
        let lang = LspLanguage::parse(&req.language)?;
        let (instance, restarted, _) = self.ensure_instance(&req.workspace_root, lang).await?;
        let doc_path = resolve_doc_path(&instance.workspace_root, &req.file_path);
        let uri = path_to_uri(&doc_path)?;

        match req.action.as_str() {
            "open" => {
                instance.open_docs.lock().await.insert(
                    uri.clone(),
                    OpenDocState {
                        file_path: doc_path.to_string_lossy().into_owned(),
                        version: req.version,
                        text: req.text.clone(),
                    },
                );
                instance
                    .notify(
                        "textDocument/didOpen",
                        json!({
                            "textDocument": {
                                "uri": uri,
                                "languageId": lang.language_id_for_path(&doc_path),
                                "version": req.version,
                                "text": req.text,
                            }
                        }),
                    )
                    .await?;
            }
            "change" => {
                instance.open_docs.lock().await.insert(
                    uri.clone(),
                    OpenDocState {
                        file_path: doc_path.to_string_lossy().into_owned(),
                        version: req.version,
                        text: req.text.clone(),
                    },
                );
                instance
                    .notify(
                        "textDocument/didChange",
                        json!({
                            "textDocument": {
                                "uri": uri,
                                "version": req.version,
                            },
                            "contentChanges": [{ "text": req.text }],
                        }),
                    )
                    .await?;
            }
            "save" => {
                instance
                    .notify(
                        "textDocument/didSave",
                        json!({
                            "textDocument": { "uri": uri },
                            "text": req.text,
                        }),
                    )
                    .await?;
            }
            "close" => {
                instance.open_docs.lock().await.remove(&uri);
                instance.raw_diagnostics.lock().await.remove(&uri);
                instance
                    .notify(
                        "textDocument/didClose",
                        json!({ "textDocument": { "uri": uri } }),
                    )
                    .await?;
            }
            other => return Err(format!("未知 doc_sync action: {other}")),
        }

        let diags = instance
            .diagnostics
            .lock()
            .await
            .values()
            .flatten()
            .cloned()
            .collect();
        Ok(LspDocSyncResp {
            ok: true,
            restarted,
            diagnostics: diags,
        })
    }

    /// 执行 LSP 查询（定义跳转 / 引用 / 悬停 / 重命名 / 代码动作 / 工作区符号 / 诊断）。
    pub async fn query(&self, req: &LspQueryReq) -> Result<LspQueryResp, String> {
        let lang = LspLanguage::parse(&req.language)?;
        let (mut instance, mut restarted, _) =
            self.ensure_instance(&req.workspace_root, lang).await?;
        let t0 = Instant::now();

        let mut resp = LspQueryResp {
            restarted,
            indexing: *instance.indexing.borrow(),
            ..Default::default()
        };

        if req.kind == "rename_preview" && resp.indexing == Some(true) {
            return Err("正在建立索引，请稍后再试".into());
        }

        // 索引期间的悬停请求可能占满整个超时时间，先让界面提示稍后再试。
        if req.kind == "diagnostics"
            || (matches!(req.kind.as_str(), "hover" | "completion" | "signature")
                && resp.indexing == Some(true))
        {
            resp.diagnostics = instance
                .diagnostics
                .lock()
                .await
                .values()
                .flatten()
                .cloned()
                .collect();
            resp.elapsed_ms = t0.elapsed().as_millis() as u64;
            return Ok(resp);
        }

        if req.kind == "workspace_symbol" {
            let val = match instance
                .request("workspace/symbol", json!({ "query": req.query }))
                .await
            {
                Ok(v) => v,
                Err(_) if !instance.alive.load(Ordering::SeqCst) => {
                    // 崩溃后立即自动拉起并重试一次
                    let (new_inst, r2, _) = self.ensure_instance(&req.workspace_root, lang).await?;
                    restarted |= r2;
                    resp.restarted = restarted;
                    instance = new_inst;
                    resp.indexing = *instance.indexing.borrow();
                    instance
                        .request("workspace/symbol", json!({ "query": req.query }))
                        .await?
                }
                Err(e) => return Err(e),
            };
            resp.symbols = parse_workspace_symbols(&val);
            resp.indexing = resp.indexing.max(*instance.indexing.borrow());
            resp.elapsed_ms = t0.elapsed().as_millis() as u64;
            return Ok(resp);
        }

        let doc_path = resolve_doc_path(&instance.workspace_root, &req.file_path);
        let uri = path_to_uri(&doc_path)?;

        let rpc_res = self.dispatch_doc_rpc(&instance, req, &uri).await;
        let val = match rpc_res {
            Ok(v) => v,
            Err(_) if !instance.alive.load(Ordering::SeqCst) => {
                let (new_inst, r2, _) = self.ensure_instance(&req.workspace_root, lang).await?;
                restarted |= r2;
                resp.restarted = restarted;
                instance = new_inst;
                resp.indexing = *instance.indexing.borrow();
                self.dispatch_doc_rpc(&instance, req, &uri).await?
            }
            Err(e) => return Err(e),
        };

        // 查询期间才开始索引时，空结果也可能只是暂时的。
        resp.indexing = resp.indexing.max(*instance.indexing.borrow());
        match req.kind.as_str() {
            "definition" | "references" => {
                resp.locations = parse_locations(&val);
            }
            "hover" => {
                resp.hover_markdown = parse_hover(&val);
            }
            "completion" => resp.completions = assistance::completions(&val, req),
            "signature" => resp.signature = assistance::signature(&val),
            "formatting" if !val.is_null() => {
                let edits = val.as_array().ok_or("格式化结果不是编辑列表")?;
                resp.edits = edits
                    .iter()
                    .map(|edit| parse_text_edit(&req.file_path, edit))
                    .collect::<Option<Vec<_>>>()
                    .ok_or("格式化结果有无效的编辑区间")?;
            }
            "formatting" => {}
            "rename" | "rename_preview" => {
                let preview = req.kind == "rename_preview";
                if preview && resp.indexing == Some(true) {
                    return Err("正在建立索引，请稍后再试".into());
                }
                let (edits, files) = rename::parse(&instance, &val, preview).await?;
                resp.edits = edits;
                resp.rename_files = files;
                if preview {
                    resp.elapsed_ms = t0.elapsed().as_millis() as u64;
                    return Ok(resp);
                }
            }
            "code_action" => {
                resp.action_titles = parse_code_action_titles(&val);
                if let Some(arr) = val.as_array() {
                    let mut candidates: Vec<Value> = arr
                        .iter()
                        .filter(|item| item.is_object())
                        .cloned()
                        .collect();
                    candidates.sort_by_key(assistance::code_action_priority);
                    for mut item in candidates.into_iter().take(20) {
                        if item.get("edit").is_none() && item.get("data").is_some() {
                            match instance.request("codeAction/resolve", item.clone()).await {
                                Ok(resolved) if resolved.is_object() => item = resolved,
                                _ => continue,
                            }
                        }
                        if let Some(action) = assistance::code_action(
                            &instance.workspace_root,
                            &uri,
                            &req.file_path,
                            &item,
                        ) {
                            resp.code_actions.push(action);
                        }
                    }
                }
            }
            other => return Err(format!("未知 LSP 查询类型: {other}")),
        }

        resp.diagnostics = instance
            .diagnostics
            .lock()
            .await
            .values()
            .flatten()
            .cloned()
            .collect();
        resp.elapsed_ms = t0.elapsed().as_millis() as u64;
        Ok(resp)
    }

    async fn dispatch_doc_rpc(
        &self,
        instance: &LspInstance,
        req: &LspQueryReq,
        uri: &str,
    ) -> Result<Value, String> {
        let pos = json!({ "line": req.line, "character": req.col_utf16 });
        match req.kind.as_str() {
            "document_symbol" => {
                instance
                    .request(
                        "textDocument/documentSymbol",
                        json!({ "textDocument": { "uri": uri } }),
                    )
                    .await
            }
            "formatting" => {
                let config = load_resolved_config(None, &instance.workspace_root);
                instance
                    .request(
                        "textDocument/formatting",
                        json!({
                            "textDocument": { "uri": uri },
                            "options": {
                                "tabSize": config.effective.editor.tab_size,
                                "insertSpaces": instance.language != LspLanguage::Go,
                            }
                        }),
                    )
                    .await
            }
            "definition" | "implementation" | "completion" | "signature" => {
                let method = match req.kind.as_str() {
                    "implementation" => "textDocument/implementation",
                    "completion" => "textDocument/completion",
                    "signature" => "textDocument/signatureHelp",
                    _ => "textDocument/definition",
                };
                instance
                    .request(
                        method,
                        json!({
                            "textDocument": { "uri": uri },
                            "position": pos,
                        }),
                    )
                    .await
            }
            "references" => {
                instance
                    .request(
                        "textDocument/references",
                        json!({
                            "textDocument": { "uri": uri },
                            "position": pos,
                            "context": { "includeDeclaration": true },
                        }),
                    )
                    .await
            }
            "hover" => {
                instance
                    .request(
                        "textDocument/hover",
                        json!({
                            "textDocument": { "uri": uri },
                            "position": pos,
                        }),
                    )
                    .await
            }
            "rename" | "rename_preview" => {
                if req.query.trim().is_empty() || req.query.contains(['\n', '\r', '\0']) {
                    return Err("新名称为空或包含无效字符".into());
                }
                instance
                    .request(
                        "textDocument/rename",
                        json!({
                            "textDocument": { "uri": uri },
                            "position": pos,
                            "newName": req.query,
                        }),
                    )
                    .await
            }
            "code_action" => {
                let matching_diags: Vec<Value> = instance
                    .raw_diagnostics
                    .lock()
                    .await
                    .get(uri)
                    .map(|items| {
                        items
                            .iter()
                            .filter(|d| {
                                let start =
                                    d.pointer("/range/start/line")
                                        .and_then(Value::as_u64)
                                        .unwrap_or(0) as u32;
                                let end = d
                                    .pointer("/range/end/line")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(start as u64)
                                    as u32;
                                start <= req.line && req.line <= end
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                instance
                    .request(
                        "textDocument/codeAction",
                        json!({
                            "textDocument": { "uri": uri },
                            "range": { "start": pos, "end": pos },
                            "context": { "diagnostics": matching_diags },
                        }),
                    )
                    .await
            }
            other => Err(format!("未知 LSP 文档请求: {other}")),
        }
    }

    async fn ensure_instance(
        &self,
        workspace_root_raw: &str,
        language: LspLanguage,
    ) -> Result<(Arc<LspInstance>, bool, u32), String> {
        let raw_path = Path::new(workspace_root_raw);
        if !raw_path.is_dir() {
            return Err(format!("工作区目录不存在: {workspace_root_raw}"));
        }
        let canon_root = fs::canonicalize(raw_path).unwrap_or_else(|_| raw_path.to_path_buf());
        let key = (canon_root.clone(), language);

        let policy = resolve_trust_policy(&canon_root, language)?;
        let counter = {
            let mut map = self.restarts.lock().await;
            Arc::clone(
                map.entry(key.clone())
                    .or_insert_with(|| Arc::new(AtomicU32::new(0))),
            )
        };

        let mut prev_docs = Vec::new();
        let mut had_dead_prev = false;
        let existing = self.instances.lock().await.get(&key).cloned();
        if let Some(inst) = existing {
            let alive = inst.alive.load(Ordering::SeqCst);
            let policy_same = inst.policy.trusted == policy.trusted
                && inst.policy.build_scripts == policy.build_scripts
                && inst.policy.proc_macros == policy.proc_macros
                && inst.policy.server_bin == policy.server_bin;
            if alive && policy_same {
                return Ok((inst, false, counter.load(Ordering::SeqCst)));
            }
            had_dead_prev = true;
            prev_docs = inst.open_docs.lock().await.values().cloned().collect();
            inst.shutdown_clean().await;
        }

        let spawned =
            spawn_lsp_instance(canon_root.clone(), language, policy, self.disk_only).await?;
        let restart_count = if had_dead_prev {
            counter.fetch_add(1, Ordering::SeqCst) + 1
        } else {
            counter.load(Ordering::SeqCst)
        };

        for doc in prev_docs {
            if let Ok(uri) = path_to_uri(Path::new(&doc.file_path)) {
                spawned
                    .open_docs
                    .lock()
                    .await
                    .insert(uri.clone(), doc.clone());
                let _ = spawned
                    .notify(
                        "textDocument/didOpen",
                        json!({
                            "textDocument": {
                                "uri": uri,
                                "languageId": language.language_id_for_path(Path::new(&doc.file_path)),
                                "version": doc.version,
                                "text": doc.text,
                            }
                        }),
                    )
                    .await;
            }
        }

        self.instances
            .lock()
            .await
            .insert(key, Arc::clone(&spawned));
        Ok((spawned, had_dead_prev, restart_count))
    }

    /// 随守护进程退出优雅关闭全部工作区 LSP 实例。
    pub async fn shutdown_all(&self) {
        let drained: Vec<Arc<LspInstance>> = {
            let mut map = self.instances.lock().await;
            map.drain().map(|(_, v)| v).collect()
        };
        for inst in drained {
            inst.shutdown_clean().await;
        }
    }
}

fn resolve_trust_policy(canon_root: &Path, language: LspLanguage) -> Result<TrustPolicy, String> {
    let resolved = load_resolved_config(None, canon_root);
    let trusted = resolved.effective.workspace.trusted;
    let build_scripts = trusted && resolved.effective.workspace.allow_build_scripts;
    let proc_macros = trusted && resolved.effective.workspace.allow_proc_macros;

    let server_bin = match language {
        LspLanguage::Rust => {
            if let Some(custom) = resolved.effective.lsp.rust_analyzer_path {
                PathBuf::from(custom)
            } else {
                default_rust_analyzer_path()
            }
        }
        LspLanguage::Go => {
            if let Some(custom) = resolved.effective.lsp.gopls_path {
                PathBuf::from(custom)
            } else {
                default_gopls_path()
            }
        }
        LspLanguage::TypeScript => {
            if let Some(custom) = resolved.effective.lsp.ts_server_path {
                PathBuf::from(custom)
            } else {
                default_ts_server_path()
            }
        }
        LspLanguage::Python => {
            if let Some(custom) = resolved.effective.lsp.python_server_path {
                PathBuf::from(custom)
            } else {
                default_python_server_path()
            }
        }
    };

    Ok(TrustPolicy {
        trusted,
        build_scripts,
        proc_macros,
        request_timeout_ms: resolved.effective.lsp.request_timeout_ms,
        server_bin,
    })
}

/// 桌面启动时 PATH 可能不含 GOPATH/bin 或 Homebrew。
pub fn default_gopls_path() -> PathBuf {
    let name = format!("gopls{}", std::env::consts::EXE_SUFFIX);
    if let Some(gobin) = std::env::var_os("GOBIN")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        let p = gobin.join(&name);
        if p.is_file() {
            return p;
        }
    }
    if let Some(gopath) = std::env::var_os("GOPATH")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        let p = gopath.join("bin").join(&name);
        if p.is_file() {
            return p;
        }
    }
    if let Some(home) = std::env::home_dir() {
        let p = home.join("go").join("bin").join(&name);
        if p.is_file() {
            return p;
        }
    }
    find_binary(&[
        "/opt/homebrew/bin/gopls",
        "/usr/local/bin/gopls",
        "/usr/bin/gopls",
    ])
    .unwrap_or_else(|| PathBuf::from(name))
}

/// 桌面启动时 PATH 可能不含 Cargo 的 bin 目录。
pub fn default_rust_analyzer_path() -> PathBuf {
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|p| p.join(".cargo")));
    let name = format!("rust-analyzer{}", std::env::consts::EXE_SUFFIX);
    cargo_home
        .map(|home| home.join("bin").join(&name))
        .filter(|p| p.is_file())
        .or_else(|| {
            find_binary(&[
                "/opt/homebrew/bin/rust-analyzer",
                "/usr/local/bin/rust-analyzer",
            ])
        })
        .unwrap_or_else(|| PathBuf::from(name))
}

/// 桌面启动时 PATH 可能不含 nvm/pnpm/bun 等用户级 Node 全局目录。
pub fn default_ts_server_path() -> PathBuf {
    let name = format!("typescript-language-server{}", std::env::consts::EXE_SUFFIX);
    find_in_user_bin_dirs(&[&name]).unwrap_or_else(|| PathBuf::from(name))
}

/// 桌面启动时 PATH 可能不含 pyright / basedpyright / pylsp 所在目录。
pub fn default_python_server_path() -> PathBuf {
    let pyright = format!("pyright-langserver{}", std::env::consts::EXE_SUFFIX);
    let based = format!("basedpyright-langserver{}", std::env::consts::EXE_SUFFIX);
    let pylsp = format!("pylsp{}", std::env::consts::EXE_SUFFIX);
    find_in_user_bin_dirs(&[&pyright, &based, &pylsp]).unwrap_or_else(|| PathBuf::from(pyright))
}

fn find_in_user_bin_dirs(names: &[&str]) -> Option<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(nvm_bin) = std::env::var_os("NVM_BIN")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        dirs.push(nvm_bin);
    }
    if let Some(home) = std::env::home_dir() {
        dirs.push(home.join("Library").join("pnpm"));
        dirs.push(home.join(".bun").join("bin"));
        dirs.push(home.join(".local").join("bin"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.push(PathBuf::from("/usr/bin"));
    for name in names {
        for dir in &dirs {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn find_binary(candidates: &[&str]) -> Option<PathBuf> {
    candidates
        .iter()
        .map(Path::new)
        .find(|p| p.is_file())
        .map(Path::to_path_buf)
}

async fn spawn_lsp_instance(
    workspace_root: PathBuf,
    language: LspLanguage,
    policy: TrustPolicy,
    disk_only: bool,
) -> Result<Arc<LspInstance>, String> {
    let mut cmd = Command::new(&policy.server_bin);
    let bin_name = policy
        .server_bin
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if bin_name.contains("typescript-language-server")
        || bin_name.contains("pyright-langserver")
        || bin_name.contains("basedpyright-langserver")
    {
        cmd.arg("--stdio");
    }
    cmd.current_dir(&workspace_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for var in SENSITIVE_ENV_VARS {
        cmd.env_remove(var);
    }

    let mut child = cmd
        .spawn()
        .map_err(|err| format!("启动 LSP ({}) 失败: {err}", policy.server_bin.display()))?;
    let pid = child.id().unwrap_or(0);
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "无法获取 LSP stdin".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "无法获取 LSP stdout".to_string())?;

    let inst = Arc::new(LspInstance {
        workspace_root: workspace_root.clone(),
        language,
        pid,
        policy: policy.clone(),
        next_id: AtomicU64::new(1),
        alive: AtomicBool::new(true),
        indexing: watch::Sender::new(None),
        inspection: disk_only.then(inspect::Channel::default),
        stdin: AsyncMutex::new(Some(stdin)),
        child: AsyncMutex::new(Some(child)),
        pending: Arc::new(AsyncMutex::new(HashMap::new())),
        diagnostics: Arc::new(AsyncMutex::new(HashMap::new())),
        raw_diagnostics: Arc::new(AsyncMutex::new(HashMap::new())),
        open_docs: AsyncMutex::new(HashMap::new()),
    });

    let reader_inst = Arc::downgrade(&inst);
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        while let Ok(Some(msg)) = read_lsp_message(&mut reader).await {
            let Some(live) = reader_inst.upgrade() else {
                break;
            };
            handle_lsp_inbound(&live, msg).await;
        }
        if let Some(live) = reader_inst.upgrade() {
            live.alive.store(false, Ordering::SeqCst);
            let mut pend = live.pending.lock().await;
            for (_, tx) in pend.drain() {
                let _ = tx.send(Err("LSP 进程意外退出".to_string()));
            }
            if let Some(mut ch) = live.child.lock().await.take() {
                let _ = ch.wait().await;
            }
        }
    });

    let root_uri = path_to_uri(&workspace_root)?;
    let init_options = match language {
        LspLanguage::Rust => json!({
            "cargo": {
                "buildScripts": { "enable": policy.build_scripts }
            },
            "procMacro": { "enable": policy.proc_macros }
        }),
        LspLanguage::Go => json!({}),
        LspLanguage::TypeScript => json!({
            "hostInfo": "harnixd",
            "preferences": {
                "includeCompletionsForImportStatements": policy.trusted,
                "disableSuggestions": !policy.trusted
            }
        }),
        LspLanguage::Python => json!({
            "python": {
                "analysis": {
                    "autoImportCompletions": policy.trusted,
                    "diagnosticMode": if policy.trusted { "workspace" } else { "openFilesOnly" }
                }
            }
        }),
    };

    let mut init_params = json!({
        "processId": std::process::id(),
        "rootUri": root_uri,
        "workspaceFolders": [{
            "uri": root_uri,
            "name": workspace_root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("workspace"),
        }],
        "initializationOptions": init_options,
        "capabilities": {
            "textDocument": {
                "hover": { "contentFormat": ["markdown", "plaintext"] },
                "definition": { "linkSupport": true },
                "formatting": { "dynamicRegistration": false },
                "completion": { "completionItem": {
                    "snippetSupport": false,
                    "insertReplaceSupport": true
                }},
                "signatureHelp": { "signatureInformation": {
                    "documentationFormat": ["plaintext", "markdown"],
                    "parameterInformation": { "labelOffsetSupport": true },
                    "activeParameterSupport": true
                }},
                "codeAction": {
                    "dynamicRegistration": false,
                    "codeActionLiteralSupport": {
                        "codeActionKind": {
                            "valueSet": ["", "quickfix", "refactor", "refactor.extract", "refactor.inline", "refactor.rewrite", "source", "source.organizeImports"]
                        }
                    },
                    "dataSupport": true,
                    "resolveSupport": { "properties": ["edit"] }
                },
                "publishDiagnostics": { "relatedInformation": false }
            },
            "workspace": {
                "workspaceFolders": true,
                "workspaceEdit": { "documentChanges": true },
                "configuration": true
            }
        }
    });

    if language == LspLanguage::Rust {
        init_params["capabilities"]["experimental"] = json!({"serverStatusNotification": true});
    }
    if disk_only {
        init_params["capabilities"]["textDocument"]["diagnostic"] =
            json!({"dynamicRegistration":false});
        init_params["capabilities"]["textDocument"]["publishDiagnostics"]["versionSupport"] =
            json!(true);
    }
    let result = inst.request("initialize", init_params).await?;
    if let Some(channel) = &inst.inspection {
        channel.pull.store(
            result["capabilities"]["diagnosticProvider"].is_object(),
            Ordering::Relaxed,
        );
    }
    inst.notify("initialized", json!({})).await?;
    Ok(inst)
}

async fn handle_lsp_inbound(inst: &Arc<LspInstance>, msg: Value) {
    let has_id = msg.get("id").is_some();
    let method = msg.get("method").and_then(|m| m.as_str());

    match (has_id, method) {
        (true, Some(srv_method)) => {
            // 服务端发起的反向请求：立刻礼貌应答，避免 rust-analyzer/gopls 阻塞
            let id = msg.get("id").cloned().unwrap_or(Value::Null);
            let result = match srv_method {
                "workspace/configuration" => {
                    let count = msg
                        .pointer("/params/items")
                        .and_then(|v| v.as_array())
                        .map_or(1, Vec::len);
                    Value::Array(vec![json!({}); count])
                }
                "workspace/workspaceFolders" => {
                    let uri = path_to_uri(&inst.workspace_root).unwrap_or_default();
                    json!([{ "uri": uri, "name": "workspace" }])
                }
                _ => Value::Null,
            };
            let reply = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result,
            });
            let _ = inst.send_raw_json(&reply).await;
        }
        (true, None) => {
            let Some(id) = msg.get("id").and_then(|v| v.as_u64()) else {
                return;
            };
            let tx = inst.pending.lock().await.remove(&id);
            if let Some(tx) = tx {
                if let Some(err) = msg.get("error") {
                    let msg_txt = err
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("LSP error");
                    let _ = tx.send(Err(msg_txt.to_string()));
                } else {
                    let res = msg.get("result").cloned().unwrap_or(Value::Null);
                    let _ = tx.send(Ok(res));
                }
            }
        }
        (false, Some("experimental/serverStatus")) if inst.language == LspLanguage::Rust => {
            if let Some(ready) = msg.pointer("/params/quiescent").and_then(Value::as_bool) {
                inst.indexing.send_replace(Some(!ready));
            }
        }
        (false, Some("textDocument/publishDiagnostics")) => {
            if let Some(params) = msg.get("params") {
                let uri = params
                    .get("uri")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let file_path = uri_to_path_str(uri);
                let Some(items) = params["diagnostics"].as_array() else {
                    return;
                };
                let diags = parse_diagnostics(&file_path, inst.language, items);
                if let Some(channel) = &inst.inspection {
                    channel.publish(uri, &params["version"], diags);
                    return;
                }
                inst.raw_diagnostics
                    .lock()
                    .await
                    .insert(uri.to_string(), items.clone());
                inst.diagnostics.lock().await.insert(file_path, diags);
            }
        }
        _ => {}
    }
}

async fn read_lsp_message<R: AsyncBufReadExt + AsyncReadExt + Unpin>(
    reader: &mut R,
) -> Result<Option<Value>, String> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|e| format!("读取 LSP header 失败: {e}"))?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.eq_ignore_ascii_case("Content-Length")
        {
            content_length = v.trim().parse().ok();
        }
    }
    let len = content_length.ok_or_else(|| "缺少 Content-Length 头".to_string())?;
    if len > 16 * 1024 * 1024 {
        return Err(format!("LSP 消息过大: {len}"));
    }
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .await
        .map_err(|e| format!("读取 LSP body 失败: {e}"))?;
    let val: Value =
        serde_json::from_slice(&buf).map_err(|e| format!("解析 LSP JSON 失败: {e}"))?;
    Ok(Some(val))
}

fn resolve_doc_path(workspace_root: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        workspace_root.join(p)
    };
    fs::canonicalize(&joined).unwrap_or(joined)
}

fn path_to_uri(path: &Path) -> Result<String, String> {
    Url::from_file_path(path)
        .map(|u| u.to_string())
        .map_err(|()| format!("无法将路径转为 file:// URI: {}", path.display()))
}

fn uri_to_path_str(uri: &str) -> String {
    Url::parse(uri)
        .ok()
        .and_then(|u| u.to_file_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| uri.to_string())
}

fn parse_locations(val: &Value) -> Vec<LspLocation> {
    let items = match val {
        Value::Null => return Vec::new(),
        Value::Array(arr) => arr.clone(),
        obj @ Value::Object(_) => vec![obj.clone()],
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for item in items {
        let (uri, range) = if let Some(target_uri) = item.get("targetUri").and_then(|v| v.as_str())
        {
            (
                target_uri,
                item.get("targetSelectionRange")
                    .or_else(|| item.get("targetRange")),
            )
        } else {
            (
                item.get("uri").and_then(|v| v.as_str()).unwrap_or_default(),
                item.get("range"),
            )
        };
        if uri.is_empty() {
            continue;
        }
        let line = range
            .and_then(|r| r.pointer("/start/line"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;
        let col = range
            .and_then(|r| r.pointer("/start/character"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;
        let file_path = uri_to_path_str(uri);
        out.push(LspLocation {
            file_path: file_path.clone(),
            line,
            col_utf16: col,
            preview: format!("{file_path}:{}:{}", line + 1, col + 1),
        });
    }
    out
}

fn parse_hover(val: &Value) -> String {
    let Some(contents) = val.get("contents") else {
        return String::new();
    };
    match contents {
        Value::String(s) => s.clone(),
        Value::Object(map) => map
            .get("value")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|v| match v {
                Value::String(s) => Some(s.as_str()),
                Value::Object(m) => m.get("value").and_then(|s| s.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

fn parse_workspace_symbols(val: &Value) -> Vec<LspSymbol> {
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let name = item.get("name")?.as_str()?.to_string();
            let kind = format!("{}", item.get("kind").and_then(|v| v.as_u64()).unwrap_or(0));
            let container = item
                .get("containerName")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let loc = item
                .get("location")
                .and_then(|l| parse_locations(l).into_iter().next());
            Some(LspSymbol {
                name,
                kind,
                container,
                location: loc,
            })
        })
        .collect()
}

fn parse_text_edit(file_path: &str, edit: &Value) -> Option<LspTextEdit> {
    let coordinate =
        |point: &str, name: &str| u32::try_from(edit["range"][point][name].as_u64()?).ok();
    Some(LspTextEdit {
        file_path: file_path.into(),
        start_line: coordinate("start", "line")?,
        start_col_utf16: coordinate("start", "character")?,
        end_line: coordinate("end", "line")?,
        end_col_utf16: coordinate("end", "character")?,
        new_text: edit["newText"].as_str()?.into(),
    })
}

fn parse_code_action_titles(val: &Value) -> Vec<String> {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.get("title").and_then(|v| v.as_str()).map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_diagnostics(file_path: &str, lang: LspLanguage, arr: &[Value]) -> Vec<LspDiagnostic> {
    let mut diags = Vec::with_capacity(arr.len());
    for item in arr {
        let start = item.pointer("/range/start");
        let end = item.pointer("/range/end");
        let sev_num = item.get("severity").and_then(|v| v.as_u64()).unwrap_or(1);
        let severity = match sev_num {
            1 => "error",
            2 => "warning",
            3 => "info",
            _ => "hint",
        };
        diags.push(LspDiagnostic {
            file_path: file_path.to_string(),
            line: start
                .and_then(|s| s.get("line"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32,
            col_utf16: start
                .and_then(|s| s.get("character"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32,
            end_line: end
                .and_then(|s| s.get("line"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32,
            end_col_utf16: end
                .and_then(|s| s.get("character"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32,
            severity: severity.to_string(),
            message: item
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            source: item
                .get("source")
                .and_then(|v| v.as_str())
                .unwrap_or(lang.as_str())
                .to_string(),
        });
    }
    diags
}
