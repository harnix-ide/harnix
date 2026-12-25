use super::{LspInstance, LspLanguage, Value, parse_text_edit, path_to_uri};
use harnix_protocol::{FsReadReq, LspRenameFile, LspTextEdit};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::Component;
use url::Url;

const MAX_FILE: u64 = 2 * 1024 * 1024;
const MAX_PREVIEW: usize = 8 * 1024 * 1024;

pub(super) async fn parse(
    instance: &LspInstance,
    value: &Value,
    preview: bool,
) -> Result<(Vec<LspTextEdit>, Vec<LspRenameFile>), String> {
    let root = fs::canonicalize(&instance.workspace_root)
        .unwrap_or_else(|_| instance.workspace_root.clone());
    let root = &root;
    let mut edits = Vec::new();
    let mut files = BTreeMap::new();
    let mut remaining = MAX_PREVIEW;
    let docs = instance.open_docs.lock().await;
    let mut collect = |uri: &str, version: &Value, list: &Value| -> Result<(), String> {
        let path = Url::parse(uri)
            .ok()
            .filter(|u| u.scheme() == "file" && u.query().is_none() && u.fragment().is_none())
            .and_then(|u| u.to_file_path().ok())
            .ok_or("重命名只支持工作区文件")?;
        let path = fs::canonicalize(&path).unwrap_or(path);
        let rel = path
            .strip_prefix(root)
            .map_err(|_| "不能重命名工作区外的文件")?;
        if rel
            .components()
            .any(|c| !matches!(c, Component::Normal(name) if name != ".git"))
        {
            return Err("重命名的文件路径无效".into());
        }
        let open = docs.get(&path_to_uri(&path)?);
        // gopls 0.16 对未打开的文件返回 0，按磁盘内容核对。
        let disk_version =
            instance.language == LspLanguage::Go && open.is_none() && version.as_i64() == Some(0);
        if !version.is_null()
            && !disk_version
            && (open.is_none() || version.as_i64() != open.map(|doc| i64::from(doc.version)))
        {
            return Err(format!("文件版本已变化，请重新预览 {}", rel.display()));
        }
        let items = list.as_array().ok_or("重命名结果缺少编辑列表")?;
        if items.is_empty() {
            return Ok(());
        }
        let rel_name = rel.to_string_lossy().replace('\\', "/");
        let name = if preview {
            rel_name
        } else {
            path.to_string_lossy().into_owned()
        };
        if preview {
            files.entry(name.clone()).or_insert_with(|| {
                open.map_or_else(String::new, |doc| {
                    format!("{:x}", Sha256::digest(doc.text.as_bytes()))
                })
            });
        }
        for item in items {
            let edit = parse_text_edit(&name, item).ok_or("重命名结果有无效的编辑区间")?;
            if edits.len() >= 10000 {
                return Err("一次最多重命名 10000 处".into());
            }
            remaining = remaining
                .checked_sub(edit.file_path.len() + edit.new_text.len() + 64)
                .ok_or("重命名结果过大")?;
            edits.push(edit);
        }
        Ok(())
    };
    match (value.get("changes"), value.get("documentChanges")) {
        (Some(Value::Object(changes)), None) => {
            for (uri, items) in changes {
                collect(uri, &Value::Null, items)?;
            }
        }
        (None, Some(Value::Array(changes))) => {
            for change in changes {
                if change.get("kind").is_some() {
                    return Err("重命名需要创建、删除或移动文件，已取消整批修改".into());
                }
                let doc = &change["textDocument"];
                collect(
                    doc["uri"].as_str().ok_or("重命名结果缺少文件路径")?,
                    &doc["version"],
                    &change["edits"],
                )?;
            }
        }
        (None, None) if value.is_null() || value.as_object().is_some_and(|o| o.is_empty()) => (),
        _ => return Err("无法识别重命名结果".into()),
    }
    drop(docs);
    if files.is_empty() {
        return Ok((edits, Vec::new()));
    }
    // 两次查询的顺序可能不同，桌面端要逐项比对。
    edits.sort_unstable_by(|a, b| {
        a.file_path.cmp(&b.file_path).then(
            (a.start_line, a.start_col_utf16, a.end_line, a.end_col_utf16).cmp(&(
                b.start_line,
                b.start_col_utf16,
                b.end_line,
                b.end_col_utf16,
            )),
        )
    });
    let root = root.clone();
    let snapshots = tokio::task::spawn_blocking(move || {
        let mut snapshots = Vec::new();
        for (rel_path, open_sha256) in files {
            let rel_os = rel_path.replace('/', std::path::MAIN_SEPARATOR_STR);
            let path = root.join(&rel_os);
            if path.canonicalize().as_ref().ok() != Some(&path) {
                return Err(format!("文件不存在或路径含符号链接 {rel_path}"));
            }
            let meta = path.metadata().map_err(|e| e.to_string())?;
            if !meta.is_file() || meta.len() > MAX_FILE || meta.permissions().readonly() {
                return Err(format!(
                    "无法修改文件，文件只读、不是普通文件或超过 2 MB {rel_path}"
                ));
            }
            let mut disk = crate::transfer::handle_fs_read(&FsReadReq {
                workspace_root: root.to_string_lossy().into_owned(),
                rel_path: rel_path.clone(),
                max_bytes: MAX_FILE,
            })?;
            if disk.truncated || format!("{:x}", Sha256::digest(&disk.content)) != disk.sha256 {
                return Err(format!("文件已变化，请重新预览 {rel_path}"));
            }
            remaining = remaining
                .checked_sub(disk.content.len() + rel_path.len() + 200)
                .ok_or("重命名预览超过 8 MB")?;
            if !open_sha256.is_empty() {
                disk.content = Vec::new();
            }
            snapshots.push(LspRenameFile {
                rel_path,
                open_sha256,
                disk: Some(disk),
            });
        }
        Ok::<_, String>(snapshots)
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok((edits, snapshots))
}
