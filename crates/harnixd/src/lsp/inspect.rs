//! Agent 按需检查磁盘文件，独立于编辑器的未保存缓冲区。

use super::*;
use tokio::sync::broadcast;

struct Publication {
    uri: String,
    version: Option<u64>,
    diagnostics: Vec<LspDiagnostic>,
}

pub(super) struct Channel {
    pub(super) pull: AtomicBool,
    // 每个工作区、每种语言一次打开一个文件，关掉后再处理下一条请求。
    serial: AsyncMutex<u64>,
    published: broadcast::Sender<Arc<Publication>>,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            pull: AtomicBool::new(false),
            serial: AsyncMutex::new(0),
            published: broadcast::channel(32).0,
        }
    }
}

impl Channel {
    pub(super) fn publish(&self, uri: &str, version: &Value, diagnostics: Vec<LspDiagnostic>) {
        if !version.is_null() && version.as_u64().is_none() {
            return;
        }
        let _ = self.published.send(Arc::new(Publication {
            uri: uri.into(),
            version: version.as_u64(),
            diagnostics,
        }));
    }
}

impl LspManager {
    pub(crate) fn disk_only() -> Self {
        Self {
            disk_only: true,
            ..Self::new()
        }
    }

    pub(crate) async fn inspect_workspace_symbols(
        &self,
        workspace_root: &str,
        language: &str,
        query: &str,
    ) -> Result<Vec<LspSymbol>, String> {
        let lang = LspLanguage::parse(language)?;
        let (inst, _, _) = self.ensure_instance(workspace_root, lang).await?;
        let channel = inst.inspection.as_ref().ok_or("未启用磁盘查询")?;
        let _serial = channel.serial.lock().await;
        let timeout = Duration::from_millis(inst.policy.request_timeout_ms.max(500));
        let mut indexing = inst.indexing.subscribe();
        if lang == LspLanguage::Rust || *indexing.borrow() == Some(true) {
            tokio::time::timeout(
                timeout.max(Duration::from_secs(20)),
                indexing.wait_for(|s| *s == Some(false)),
            )
            .await
            .map_err(|_| "索引尚未就绪，无法确认结果，请稍后重试")?
            .map_err(|_| "语言服务已退出")?;
        }
        let val = inst
            .request("workspace/symbol", json!({ "query": query }))
            .await?;
        Ok(parse_workspace_symbols(&val))
    }

    pub(crate) async fn inspect_document_symbols(
        &self,
        workspace_root: &str,
        rel_path: &str,
        language: &str,
    ) -> Result<String, String> {
        let lang = LspLanguage::parse(language)?;
        let (inst, _, _) = self.ensure_instance(workspace_root, lang).await?;
        let channel = inst.inspection.as_ref().ok_or("未启用磁盘查询")?;
        let mut serial = channel.serial.lock().await;
        let path = inst.workspace_root.join(rel_path);
        let contents = read_source(&inst.workspace_root, &path).await?;
        let text = contents.trim_start_matches('\u{feff}');
        *serial += 1;
        let version = *serial;
        let uri = path_to_uri(&path)?;
        inst.notify(
            "textDocument/didOpen",
            json!({"textDocument":{
                "uri":uri,"languageId":lang.language_id_for_path(&path),"version":version,"text":text
            }}),
        )
        .await?;
        let timeout = Duration::from_millis(inst.policy.request_timeout_ms.max(500));
        let query = async {
            let mut indexing = inst.indexing.subscribe();
            if lang == LspLanguage::Rust || *indexing.borrow() == Some(true) {
                tokio::time::timeout(
                    timeout.max(Duration::from_secs(20)),
                    indexing.wait_for(|s| *s == Some(false)),
                )
                .await
                .map_err(|_| "索引尚未就绪，无法确认结果，请稍后重试")?
                .map_err(|_| "语言服务已退出")?;
            }
            let val = inst
                .request(
                    "textDocument/documentSymbol",
                    json!({ "textDocument": { "uri": uri } }),
                )
                .await?;
            Ok::<Value, String>(val)
        }
        .await;
        close_inspected_doc(&inst, channel, lang, &uri).await?;
        let val = query?;
        if contents != read_source(&inst.workspace_root, &path).await? {
            return Err("检查期间文件已变化，请重新读取".into());
        }
        let mut rows = Vec::new();
        format_document_symbols(&val, 0, &mut rows);
        if rows.is_empty() {
            Ok(format!("文件 `{rel_path}` 未返回符号大纲"))
        } else {
            Ok(format!("// {rel_path} 符号大纲\n{}", rows.join("\n")))
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn inspect_call_hierarchy(
        &self,
        workspace_root: &str,
        rel_path: &str,
        language: &str,
        incoming: bool,
        line: u32,
        col_utf16: u32,
    ) -> Result<Vec<String>, String> {
        let lang = LspLanguage::parse(language)?;
        let (inst, _, _) = self.ensure_instance(workspace_root, lang).await?;
        let channel = inst.inspection.as_ref().ok_or("未启用磁盘查询")?;
        let mut serial = channel.serial.lock().await;
        let path = inst.workspace_root.join(rel_path);
        let contents = read_source(&inst.workspace_root, &path).await?;
        let text = contents.trim_start_matches('\u{feff}');
        validate_position(text, line, col_utf16)?;
        *serial += 1;
        let version = *serial;
        let uri = path_to_uri(&path)?;
        inst.notify(
            "textDocument/didOpen",
            json!({"textDocument":{
                "uri":uri,"languageId":lang.language_id_for_path(&path),"version":version,"text":text
            }}),
        )
        .await?;
        let timeout = Duration::from_millis(inst.policy.request_timeout_ms.max(500));
        let query = async {
            let mut indexing = inst.indexing.subscribe();
            if lang == LspLanguage::Rust || *indexing.borrow() == Some(true) {
                tokio::time::timeout(
                    timeout.max(Duration::from_secs(20)),
                    indexing.wait_for(|s| *s == Some(false)),
                )
                .await
                .map_err(|_| "索引尚未就绪，无法确认结果，请稍后重试")?
                .map_err(|_| "语言服务已退出")?;
            }
            let prepared = inst
                .request(
                    "textDocument/prepareCallHierarchy",
                    json!({
                        "textDocument": { "uri": uri },
                        "position": { "line": line, "character": col_utf16 },
                    }),
                )
                .await?;
            let Some(item) = prepared.as_array().and_then(|arr| arr.first()) else {
                return Ok::<Value, String>(Value::Array(Vec::new()));
            };
            let method = if incoming {
                "callHierarchy/incomingCalls"
            } else {
                "callHierarchy/outgoingCalls"
            };
            inst.request(method, json!({ "item": item })).await
        }
        .await;
        close_inspected_doc(&inst, channel, lang, &uri).await?;
        let val = query?;
        if contents != read_source(&inst.workspace_root, &path).await? {
            return Err("检查期间文件已变化，请重新读取".into());
        }
        let field = if incoming { "from" } else { "to" };
        let mut rows = Vec::new();
        if let Some(arr) = val.as_array() {
            for entry in arr {
                let Some(sym) = entry.get(field) else {
                    continue;
                };
                let name = sym.get("name").and_then(Value::as_str).unwrap_or("?");
                let kind =
                    lsp_symbol_kind_label(sym.get("kind").and_then(Value::as_u64).unwrap_or(0));
                let uri_str = sym.get("uri").and_then(Value::as_str).unwrap_or("");
                let target_path = Url::parse(uri_str)
                    .ok()
                    .and_then(|u| u.to_file_path().ok())
                    .and_then(|p| {
                        p.strip_prefix(&inst.workspace_root)
                            .ok()
                            .map(|r| r.display().to_string().replace('\\', "/"))
                    });
                let Some(rel_target) = target_path else {
                    continue;
                };
                let start = sym
                    .pointer("/selectionRange/start")
                    .or_else(|| sym.pointer("/range/start"));
                let line_1 = start
                    .and_then(|s| s.get("line"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    + 1;
                let col_1 = start
                    .and_then(|s| s.get("character"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    + 1;
                rows.push(format!("[{kind}] {name} -> {rel_target}:{line_1}:{col_1}"));
            }
        }
        Ok(rows)
    }

    pub(crate) async fn inspect(&self, req: &LspQueryReq) -> Result<LspQueryResp, String> {
        if !matches!(
            req.kind.as_str(),
            "diagnostics" | "definition" | "references" | "hover" | "implementation"
        ) {
            return Err("不支持此查询".into());
        }
        let lang = LspLanguage::parse(&req.language)?;
        let (inst, _, _) = self.ensure_instance(&req.workspace_root, lang).await?;
        let channel = inst.inspection.as_ref().ok_or("未启用磁盘查询")?;
        let mut serial = channel.serial.lock().await;
        let path = inst.workspace_root.join(&req.file_path);
        let contents = read_source(&inst.workspace_root, &path).await?;
        let text = contents.trim_start_matches('\u{feff}');
        if req.kind != "diagnostics" {
            validate_position(text, req.line, req.col_utf16)?;
        }
        *serial += 1;
        let version = *serial;
        let uri = path_to_uri(&path)?;
        let mut published = channel.published.subscribe();
        inst.notify(
            "textDocument/didOpen",
            json!({"textDocument":{
                "uri":uri,"languageId":lang.language_id_for_path(&path),"version":version,"text":text
            }}),
        )
        .await?;
        let timeout = Duration::from_millis(inst.policy.request_timeout_ms.max(500));
        let query = async {
            let mut indexing = inst.indexing.subscribe();
            if lang == LspLanguage::Rust || *indexing.borrow() == Some(true) {
                tokio::time::timeout(
                    timeout.max(Duration::from_secs(20)),
                    indexing.wait_for(|s| *s == Some(false)),
                )
                .await
                .map_err(|_| "索引尚未就绪，无法确认结果，请稍后重试")?
                .map_err(|_| "语言服务已退出")?;
            }
            let mut resp = LspQueryResp::default();
            match req.kind.as_str() {
                "diagnostics" if channel.pull.load(Ordering::Relaxed) => {
                    let value = inst
                        .request(
                            "textDocument/diagnostic",
                            json!({"textDocument":{"uri":uri}}),
                        )
                        .await?;
                    let items = value["items"].as_array().ok_or("未收到完整的诊断结果")?;
                    resp.diagnostics = parse_diagnostics(&req.file_path, lang, items);
                }
                "diagnostics" => {
                    resp.diagnostics = wait_for_publish(
                        &mut published,
                        &uri,
                        version,
                        lang == LspLanguage::TypeScript,
                        timeout,
                    )
                    .await?;
                }
                kind => {
                    let result = self.dispatch_doc_rpc(&inst, req, &uri).await?;
                    if kind == "hover" {
                        resp.hover_markdown = parse_hover(&result);
                    } else {
                        resp.locations = parse_locations(&result);
                    }
                }
            }
            if *indexing.borrow() == Some(true) {
                return Err("正在更新索引，请稍后重试".to_string());
            }
            Ok(resp)
        }
        .await;
        close_inspected_doc(&inst, channel, lang, &uri).await?;
        let result = query?;
        if contents != read_source(&inst.workspace_root, &path).await? {
            return Err("检查期间文件已变化，请重新读取".into());
        }
        Ok(result)
    }

    pub(crate) async fn inspect_rename(
        &self,
        workspace_root: &str,
        rel_path: &str,
        language: &str,
        line: u32,
        col_utf16: u32,
        new_name: &str,
    ) -> Result<Vec<LspTextEdit>, String> {
        if new_name.trim().is_empty() || new_name.contains(['\n', '\r', '\0']) {
            return Err("新名称为空或包含无效字符".into());
        }
        let lang = LspLanguage::parse(language)?;
        let (inst, _, _) = self.ensure_instance(workspace_root, lang).await?;
        let channel = inst.inspection.as_ref().ok_or("未启用磁盘查询")?;
        let mut serial = channel.serial.lock().await;
        let path = inst.workspace_root.join(rel_path);
        let contents = read_source(&inst.workspace_root, &path).await?;
        let text = contents.trim_start_matches('\u{feff}');
        validate_position(text, line, col_utf16)?;
        *serial += 1;
        let version = *serial;
        let uri = path_to_uri(&path)?;
        inst.notify(
            "textDocument/didOpen",
            json!({"textDocument":{
                "uri":uri,"languageId":lang.language_id_for_path(&path),"version":version,"text":text
            }}),
        )
        .await?;
        let timeout = Duration::from_millis(inst.policy.request_timeout_ms.max(500));
        let query = async {
            let mut indexing = inst.indexing.subscribe();
            if lang == LspLanguage::Rust || *indexing.borrow() == Some(true) {
                tokio::time::timeout(
                    timeout.max(Duration::from_secs(20)),
                    indexing.wait_for(|s| *s == Some(false)),
                )
                .await
                .map_err(|_| "索引尚未就绪，无法确认结果，请稍后重试")?
                .map_err(|_| "语言服务已退出")?;
            }
            let val = inst
                .request(
                    "textDocument/rename",
                    json!({
                        "textDocument": { "uri": uri },
                        "position": { "line": line, "character": col_utf16 },
                        "newName": new_name,
                    }),
                )
                .await?;
            inst.open_docs.lock().await.insert(
                uri.clone(),
                OpenDocState {
                    file_path: rel_path.to_string(),
                    version: version as i32,
                    text: text.to_string(),
                },
            );
            let parsed = rename::parse(&inst, &val, false).await;
            inst.open_docs.lock().await.remove(&uri);
            let (edits, _files) = parsed?;
            Ok::<Vec<LspTextEdit>, String>(edits)
        }
        .await;
        close_inspected_doc(&inst, channel, lang, &uri).await?;
        let edits = query?;
        if contents != read_source(&inst.workspace_root, &path).await? {
            return Err("重命名期间文件已变化，请重新读取".into());
        }
        Ok(edits)
    }

    pub(crate) async fn inspect_code_actions(
        &self,
        workspace_root: &str,
        rel_path: &str,
        language: &str,
        line: u32,
        col_utf16: u32,
    ) -> Result<Vec<harnix_protocol::LspCodeAction>, String> {
        let lang = LspLanguage::parse(language)?;
        let (inst, _, _) = self.ensure_instance(workspace_root, lang).await?;
        let channel = inst.inspection.as_ref().ok_or("未启用磁盘查询")?;
        let mut serial = channel.serial.lock().await;
        let path = inst.workspace_root.join(rel_path);
        let contents = read_source(&inst.workspace_root, &path).await?;
        let text = contents.trim_start_matches('\u{feff}');
        validate_position(text, line, col_utf16)?;
        *serial += 1;
        let version = *serial;
        let uri = path_to_uri(&path)?;
        let mut published = channel.published.subscribe();
        inst.notify(
            "textDocument/didOpen",
            json!({"textDocument":{
                "uri":uri,"languageId":lang.language_id_for_path(&path),"version":version,"text":text
            }}),
        )
        .await?;
        let timeout = Duration::from_millis(inst.policy.request_timeout_ms.max(500));
        let query = async {
            let mut indexing = inst.indexing.subscribe();
            if lang == LspLanguage::Rust || *indexing.borrow() == Some(true) {
                tokio::time::timeout(
                    timeout.max(Duration::from_secs(20)),
                    indexing.wait_for(|s| *s == Some(false)),
                )
                .await
                .map_err(|_| "索引尚未就绪，无法确认结果，请稍后重试")?
                .map_err(|_| "语言服务已退出")?;
            }
            let diag_items: Vec<Value> = if channel.pull.load(Ordering::Relaxed) {
                inst.request(
                    "textDocument/diagnostic",
                    json!({"textDocument":{"uri":uri}}),
                )
                .await
                .ok()
                .and_then(|v| v["items"].as_array().cloned())
                .unwrap_or_default()
            } else {
                let _ = wait_for_publish(
                    &mut published,
                    &uri,
                    version,
                    lang == LspLanguage::TypeScript,
                    timeout.min(Duration::from_secs(4)),
                )
                .await;
                inst.raw_diagnostics
                    .lock()
                    .await
                    .get(&uri)
                    .cloned()
                    .unwrap_or_default()
            };
            let matching_diags: Vec<Value> = diag_items
                .into_iter()
                .filter(|d| {
                    let start = d
                        .pointer("/range/start/line")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as u32;
                    let end = d
                        .pointer("/range/end/line")
                        .and_then(Value::as_u64)
                        .unwrap_or(start as u64) as u32;
                    start <= line && line <= end
                })
                .collect();
            let pos = json!({ "line": line, "character": col_utf16 });
            let val = inst
                .request(
                    "textDocument/codeAction",
                    json!({
                        "textDocument": { "uri": uri },
                        "range": { "start": pos, "end": pos },
                        "context": { "diagnostics": matching_diags },
                    }),
                )
                .await?;
            let mut actions = Vec::new();
            if let Some(arr) = val.as_array() {
                let mut candidates: Vec<Value> = arr
                    .iter()
                    .filter(|item| item.is_object())
                    .cloned()
                    .collect();
                candidates.sort_by_key(assistance::code_action_priority);
                for mut item in candidates.into_iter().take(15) {
                    if item.get("edit").is_none() && item.get("data").is_some() {
                        match inst.request("codeAction/resolve", item.clone()).await {
                            Ok(resolved) if resolved.is_object() => item = resolved,
                            _ => continue,
                        }
                    }
                    if let Some(action) =
                        assistance::code_action(&inst.workspace_root, &uri, rel_path, &item)
                    {
                        actions.push(action);
                    }
                }
            }
            Ok::<Vec<harnix_protocol::LspCodeAction>, String>(actions)
        }
        .await;
        close_inspected_doc(&inst, channel, lang, &uri).await?;
        let actions = query?;
        if contents != read_source(&inst.workspace_root, &path).await? {
            return Err("查询期间文件已变化，请重新读取".into());
        }
        Ok(actions)
    }
}

async fn close_inspected_doc(
    inst: &LspInstance,
    channel: &Channel,
    lang: LspLanguage,
    uri: &str,
) -> Result<(), String> {
    let mut close_rx = (lang == LspLanguage::TypeScript).then(|| channel.published.subscribe());
    inst.notify("textDocument/didClose", json!({"textDocument":{"uri":uri}}))
        .await?;
    // typescript-language-server 6.x 在 didClose 后会补发一条无版本号的空诊断清理通知；
    // 趁仍持有 serial 锁消费掉它，避免误命中下一次 didOpen。
    if let Some(rx) = close_rx.as_mut() {
        let _ = tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                match rx.recv().await {
                    Ok(msg)
                        if msg.uri == uri
                            && msg.version.is_none()
                            && msg.diagnostics.is_empty() =>
                    {
                        break;
                    }
                    Ok(_) => continue,
                    Err(_) => break,
                }
            }
        })
        .await;
    }
    Ok(())
}

async fn wait_for_publish(
    published: &mut broadcast::Receiver<Arc<Publication>>,
    uri: &str,
    version: u64,
    allow_unversioned: bool,
    timeout: Duration,
) -> Result<Vec<LspDiagnostic>, String> {
    let settle_window = Duration::from_millis(500).min(timeout);
    let wait = async {
        let mut empty_deadline: Option<tokio::time::Instant> = None;
        loop {
            let recv = if let Some(deadline) = empty_deadline {
                match tokio::time::timeout_at(deadline, published.recv()).await {
                    Ok(res) => res,
                    Err(_) => return Ok(Vec::new()),
                }
            } else {
                published.recv().await
            };
            let msg = recv.map_err(|_| "诊断通知已过期，请重试")?;
            let version_ok =
                msg.version == Some(version) || (allow_unversioned && msg.version.is_none());
            if msg.uri != uri || !version_ok {
                continue;
            }
            if allow_unversioned && msg.version.is_none() && msg.diagnostics.is_empty() {
                // typescript-language-server 会先发 syntaxDiag 空结果再发 semanticDiag；
                // 等一小段静默窗口，避免把中间空包误判为无错误。
                empty_deadline = Some(tokio::time::Instant::now() + settle_window);
                continue;
            }
            return Ok(msg.diagnostics.clone());
        }
    };
    tokio::time::timeout(timeout, wait).await.map_err(|_| {
        "尚未收到该文件当前版本的诊断，不能确认是否存在错误，请稍后重试或运行项目测试".to_owned()
    })?
}

async fn read_source(root: &Path, path: &Path) -> Result<String, String> {
    if !path.starts_with(root) || tokio::fs::canonicalize(path).await.as_deref().ok() != Some(path)
    {
        return Err("源文件不存在或不在工作区内".into());
    }
    let metadata = tokio::fs::metadata(path).await.map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.len() > 2 * 1024 * 1024 {
        return Err("只能检查不超过 2 MiB 的普通源码文件".into());
    }
    tokio::fs::read_to_string(path)
        .await
        .map_err(|e| e.to_string())
}

fn lsp_symbol_kind_label(kind: u64) -> &'static str {
    match kind {
        2 => "mod",
        3 => "ns",
        5 => "class",
        6 => "method",
        7 => "prop",
        8 => "field",
        9 => "ctor",
        10 => "enum",
        11 => "trait",
        12 => "fn",
        13 => "var",
        14 => "const",
        22 => "variant",
        23 => "struct",
        25 => "op",
        _ => "sym",
    }
}

fn format_document_symbols(val: &Value, depth: usize, out: &mut Vec<String>) {
    let Some(arr) = val.as_array() else {
        return;
    };
    let indent = "  ".repeat(depth.min(6));
    for item in arr {
        if out.len() >= 200 {
            out.push("... [符号超过 200 条，已截断]".to_string());
            return;
        }
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let kind_num = item.get("kind").and_then(Value::as_u64).unwrap_or(0);
        let kind = lsp_symbol_kind_label(kind_num);
        let range_ptr = if item.get("range").is_some() {
            item.get("range")
        } else {
            item.pointer("/location/range")
        };
        let span = match range_ptr {
            Some(r) => {
                let s = r
                    .pointer("/start/line")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    + 1;
                let e = r.pointer("/end/line").and_then(Value::as_u64).unwrap_or(0) + 1;
                if e > s {
                    format!(" (L{s}-L{e})")
                } else {
                    format!(" (L{s})")
                }
            }
            None => String::new(),
        };
        let detail = item
            .get("detail")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 60)
            .map(|s| format!(" : {s}"))
            .unwrap_or_default();
        out.push(format!("{indent}[{kind}] {name}{span}{detail}"));
        if let Some(children) = item.get("children") {
            format_document_symbols(children, depth + 1, out);
        }
    }
}

fn validate_position(text: &str, line: u32, column: u32) -> Result<(), String> {
    let line = text.lines().nth(line as usize).ok_or("行号超出文件范围")?;
    let mut offset = 0;
    for c in line.chars() {
        if offset == column {
            return Ok(());
        }
        offset += c.len_utf16() as u32;
        if offset > column {
            break;
        }
    }
    Err("请指向符号，检查 UTF-16 列号是否有效".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_column_must_point_at_a_character() {
        let src = "fn main() {\r\n    /*🦀*/ run()\r\n}";
        assert!(validate_position(src, 1, 7).is_err());
        assert!(validate_position(src, 1, 11).is_ok());
        assert!(validate_position(src, 1, 16).is_err());
        assert!(validate_position(src, 3, 0).is_err());
    }

    #[tokio::test]
    async fn only_current_file_and_version_can_confirm_empty_diagnostics() {
        let channel = Channel::default();
        let mut rx = channel.published.subscribe();
        let uri = "file:///main.rs";
        channel.publish("file:///lib.rs", &json!(2), vec![]);
        channel.publish(uri, &json!(1), vec![]);
        channel.publish(uri, &Value::Null, vec![]);
        let timeout = Duration::from_millis(20);
        assert!(
            wait_for_publish(&mut rx, uri, 2, false, timeout)
                .await
                .unwrap_err()
                .contains("不能确认")
        );
        channel.publish(uri, &json!(2), vec![]);
        assert!(
            wait_for_publish(&mut rx, uri, 2, false, timeout)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn unversioned_publish_still_rejects_wrong_uri_and_stale_version() {
        let channel = Channel::default();
        let mut rx = channel.published.subscribe();
        let uri = "file:///math.ts";
        channel.publish("file:///other.ts", &Value::Null, vec![]);
        channel.publish(uri, &json!(1), vec![]);
        let timeout = Duration::from_millis(20);
        assert!(
            wait_for_publish(&mut rx, uri, 2, true, timeout)
                .await
                .unwrap_err()
                .contains("不能确认")
        );
        channel.publish(uri, &Value::Null, vec![]);
        assert!(
            wait_for_publish(&mut rx, uri, 2, true, timeout)
                .await
                .unwrap()
                .is_empty()
        );
    }
}
