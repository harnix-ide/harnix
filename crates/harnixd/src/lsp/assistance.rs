use super::parse_text_edit;
use harnix_protocol::{LspCodeAction, LspCompletion, LspQueryReq, LspSignature, LspTextEdit};
use serde_json::Value;
use std::path::{Component, Path};
use url::Url;

fn column(pos: &Value, line: u32) -> Option<u32> {
    if pos["line"].as_u64()? != u64::from(line) {
        return None;
    }
    pos["character"].as_u64()?.try_into().ok()
}

pub(super) fn completions(result: &Value, req: &LspQueryReq) -> Vec<LspCompletion> {
    let Some(items) = result.as_array().or_else(|| result["items"].as_array()) else {
        return Vec::new();
    };
    let prefix = req.query.to_lowercase();
    let prefix_len = req.query.encode_utf16().count() as u32;
    let defaults = &result["itemDefaults"];
    items
        .iter()
        .filter_map(|item| {
            let label = item["label"].as_str()?;
            let filter = item["filterText"].as_str().unwrap_or(label);
            let format = item
                .get("insertTextFormat")
                .unwrap_or(&defaults["insertTextFormat"]);
            if label.is_empty()
                || !filter.to_lowercase().starts_with(&prefix)
                || format.as_u64() == Some(2)
                || item["additionalTextEdits"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty())
            {
                return None;
            }
            // 支持普通 TextEdit、InsertReplaceEdit 和整组候选共用的范围。
            let (range, text) = if let Some(edit) = item.get("textEdit") {
                (
                    Some(edit.get("range").or_else(|| edit.get("replace"))?),
                    edit["newText"].as_str()?,
                )
            } else {
                let range = defaults
                    .get("editRange")
                    .map(|r| r.get("replace").unwrap_or(r));
                (
                    range,
                    item["textEditText"]
                        .as_str()
                        .or_else(|| item["insertText"].as_str())
                        .unwrap_or(label),
                )
            };
            let (start, end) = if let Some(range) = range {
                (
                    column(&range["start"], req.line)?,
                    column(&range["end"], req.line)?,
                )
            } else {
                (req.col_utf16.checked_sub(prefix_len)?, req.col_utf16)
            };
            if start > req.col_utf16
                || end < req.col_utf16
                || text.is_empty()
                || text.len() > 4096
                || text.contains(['\r', '\n', '\0'])
            {
                return None;
            }
            Some(LspCompletion {
                label: label.chars().take(256).collect(),
                detail: item["detail"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .take(512)
                    .collect(),
                insert_text: text.into(),
                start_col_utf16: start,
                end_col_utf16: end,
            })
        })
        .take(100)
        .collect()
}

fn parameter_label(label: &str, value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        return Some(text.into());
    }
    let start = usize::try_from(value[0].as_u64()?).ok()?;
    let end = usize::try_from(value[1].as_u64()?).ok()?;
    let units: Vec<_> = label.encode_utf16().collect();
    String::from_utf16(units.get(start..end)?).ok()
}

fn documentation(value: &Value) -> Option<&str> {
    value.as_str().or_else(|| value["value"].as_str())
}

pub(super) fn signature(result: &Value) -> Option<LspSignature> {
    let signatures = result["signatures"].as_array()?;
    let active = result["activeSignature"].as_u64().unwrap_or(0) as usize;
    let signature = signatures.get(active).or_else(|| signatures.first())?;
    let label = signature["label"].as_str()?;
    let index = signature["activeParameter"]
        .as_u64()
        .or_else(|| result["activeParameter"].as_u64())
        .unwrap_or(0) as usize;
    let param = &signature["parameters"][index];
    let doc = documentation(&param["documentation"])
        .or_else(|| documentation(&signature["documentation"]))
        .unwrap_or_default();
    Some(LspSignature {
        label: label.chars().take(1024).collect(),
        parameter: parameter_label(label, &param["label"]).unwrap_or_default(),
        documentation: doc.chars().take(1024).collect(),
    })
}

const MAX_CODE_ACTION_EDITS: usize = 100;
const MAX_CODE_ACTION_TEXT_BYTES: usize = 128 * 1024;

pub(super) fn code_action_priority(item: &Value) -> (u8, u8) {
    let pref = u8::from(!item["isPreferred"].as_bool().unwrap_or(false));
    let kind = item["kind"].as_str().unwrap_or_default();
    let is_fix = u8::from(!kind.starts_with("quickfix"));
    (pref, is_fix)
}

pub(super) fn code_action(
    workspace_root: &Path,
    req_uri: &str,
    req_file_path: &str,
    item: &Value,
) -> Option<LspCodeAction> {
    let title = item["title"].as_str()?.trim();
    if title.is_empty() {
        return None;
    }
    let edit_obj = item.get("edit").or_else(|| {
        let cmd = item.get("command")?;
        if cmd["command"].as_str() == Some("_typescript.applyWorkspaceEdit") {
            cmd.get("arguments")?.as_array()?.first()
        } else {
            None
        }
    })?;
    if !edit_obj.is_object() {
        return None;
    }
    let edits = parse_workspace_edit_for_action(workspace_root, req_uri, req_file_path, edit_obj)?;
    if edits.is_empty() {
        return None;
    }
    Some(LspCodeAction {
        title: title.chars().take(256).collect(),
        kind: item["kind"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(64)
            .collect(),
        is_preferred: item["isPreferred"].as_bool().unwrap_or(false),
        edits,
    })
}

fn parse_workspace_edit_for_action(
    workspace_root: &Path,
    req_uri: &str,
    req_file_path: &str,
    value: &Value,
) -> Option<Vec<LspTextEdit>> {
    let mut out = Vec::new();
    let mut remaining_bytes = MAX_CODE_ACTION_TEXT_BYTES;
    let mut push_group = |uri: &str, list: &Value| -> Option<()> {
        let path = Url::parse(uri)
            .ok()
            .filter(|u| u.scheme() == "file" && u.query().is_none() && u.fragment().is_none())
            .and_then(|u| u.to_file_path().ok())?;
        let canon = path.canonicalize().unwrap_or_else(|_| path.clone());
        let rel = canon.strip_prefix(workspace_root).ok()?;
        if rel
            .components()
            .any(|c| !matches!(c, Component::Normal(name) if name != ".git"))
        {
            return None;
        }
        let target_label = if uri == req_uri {
            req_file_path.to_string()
        } else {
            canon.to_str()?.to_string()
        };
        let arr = list.as_array()?;
        for raw_edit in arr {
            let edit = parse_text_edit(&target_label, raw_edit)?;
            if edit.new_text.contains('\0') || out.len() >= MAX_CODE_ACTION_EDITS {
                return None;
            }
            remaining_bytes = remaining_bytes.checked_sub(edit.new_text.len())?;
            out.push(edit);
        }
        Some(())
    };

    if let Some(changes) = value.get("changes").and_then(Value::as_object) {
        for (uri, items) in changes {
            push_group(uri, items)?;
        }
        return Some(out);
    }
    if let Some(doc_changes) = value.get("documentChanges").and_then(Value::as_array) {
        for change in doc_changes {
            if change.get("kind").is_some() {
                return None;
            }
            let uri = change
                .pointer("/textDocument/uri")
                .and_then(Value::as_str)?;
            push_group(uri, &change["edits"])?;
        }
        return Some(out);
    }
    None
}
