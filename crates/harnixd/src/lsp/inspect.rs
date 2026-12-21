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

    pub(crate) async fn inspect(&self, req: &LspQueryReq) -> Result<LspQueryResp, String> {
        if !matches!(
            req.kind.as_str(),
            "diagnostics" | "definition" | "references" | "hover"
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
                "uri":uri,"languageId":lang.language_id(),"version":version,"text":text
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
                    resp.diagnostics =
                        wait_for_publish(&mut published, &uri, version, timeout).await?;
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
        inst.notify("textDocument/didClose", json!({"textDocument":{"uri":uri}}))
            .await?;
        let result = query?;
        if contents != read_source(&inst.workspace_root, &path).await? {
            return Err("检查期间文件已变化，请重新读取".into());
        }
        Ok(result)
    }
}

async fn wait_for_publish(
    published: &mut broadcast::Receiver<Arc<Publication>>,
    uri: &str,
    version: u64,
    timeout: Duration,
) -> Result<Vec<LspDiagnostic>, String> {
    let wait = async {
        loop {
            let msg = published
                .recv()
                .await
                .map_err(|_| "诊断通知已过期，请重试")?;
            if msg.uri != uri || msg.version != Some(version) {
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
            wait_for_publish(&mut rx, uri, 2, timeout)
                .await
                .unwrap_err()
                .contains("不能确认")
        );
        channel.publish(uri, &json!(2), vec![]);
        assert!(
            wait_for_publish(&mut rx, uri, 2, timeout)
                .await
                .unwrap()
                .is_empty()
        );
    }
}
