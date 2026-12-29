//! 100% Safe 的 `wasmtime::component::Val` 与 `harnix-plugin-sdk` 类型互转辅助。

use harnix_plugin_sdk::{
    FileSlice, HookDecision, HookEvent, HostEvent, Kv, ToolCall, ToolOutput, UiActionPayload,
};
use wasmtime::component::Val;

use crate::host::WasmError;

pub fn expect_string(v: &Val, ctx: &str) -> Result<String, WasmError> {
    match v {
        Val::String(s) => Ok(s.clone()),
        other => Err(WasmError::InvalidValue(format!(
            "{ctx} 期望 string，收到 {other:?}"
        ))),
    }
}

pub fn expect_string_list(v: &Val, max_items: usize, ctx: &str) -> Result<Vec<String>, WasmError> {
    match v {
        Val::List(items) => {
            if items.len() > max_items {
                return Err(WasmError::HostRejected(format!(
                    "{ctx} 批量项数超限：{} > {max_items}",
                    items.len()
                )));
            }
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(expect_string(item, ctx)?);
            }
            Ok(out)
        }
        other => Err(WasmError::InvalidValue(format!(
            "{ctx} 期望 list<string>，收到 {other:?}"
        ))),
    }
}

pub fn expect_u32(v: &Val, ctx: &str) -> Result<u32, WasmError> {
    match v {
        Val::U32(n) => Ok(*n),
        other => Err(WasmError::InvalidValue(format!(
            "{ctx} 期望 u32，收到 {other:?}"
        ))),
    }
}

pub fn expect_bool(v: &Val, ctx: &str) -> Result<bool, WasmError> {
    match v {
        Val::Bool(b) => Ok(*b),
        other => Err(WasmError::InvalidValue(format!(
            "{ctx} 期望 bool，收到 {other:?}"
        ))),
    }
}

pub fn expect_opt_string(v: &Val, ctx: &str) -> Result<Option<String>, WasmError> {
    match v {
        Val::Option(None) => Ok(None),
        Val::Option(Some(inner)) => Ok(Some(expect_string(inner, ctx)?)),
        other => Err(WasmError::InvalidValue(format!(
            "{ctx} 期望 option<string>，收到 {other:?}"
        ))),
    }
}

pub fn expect_headers(v: &Val, max_items: usize) -> Result<Vec<(String, String)>, WasmError> {
    match v {
        Val::List(items) => {
            if items.len() > max_items {
                return Err(WasmError::HostRejected(format!(
                    "http headers 数量超限：{} > {max_items}",
                    items.len()
                )));
            }
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Val::Tuple(pair) if pair.len() == 2 => {
                        out.push((
                            expect_string(&pair[0], "header.name")?,
                            expect_string(&pair[1], "header.value")?,
                        ));
                    }
                    other => {
                        return Err(WasmError::InvalidValue(format!(
                            "header 期望 tuple<string,string>，收到 {other:?}"
                        )));
                    }
                }
            }
            Ok(out)
        }
        other => Err(WasmError::InvalidValue(format!(
            "headers 期望 list<tuple<string,string>>，收到 {other:?}"
        ))),
    }
}

pub fn expect_opt_bytes(v: &Val, max_bytes: usize) -> Result<Option<Vec<u8>>, WasmError> {
    match v {
        Val::Option(None) => Ok(None),
        Val::Option(Some(inner)) => match inner.as_ref() {
            Val::List(bytes) => {
                if bytes.len() > max_bytes {
                    return Err(WasmError::HostRejected(format!(
                        "请求体过大：{} > {max_bytes}",
                        bytes.len()
                    )));
                }
                let mut out = Vec::with_capacity(bytes.len());
                for b in bytes {
                    match b {
                        Val::U8(n) => out.push(*n),
                        other => {
                            return Err(WasmError::InvalidValue(format!(
                                "body 期望 u8，收到 {other:?}"
                            )));
                        }
                    }
                }
                Ok(Some(out))
            }
            other => Err(WasmError::InvalidValue(format!(
                "body 期望 list<u8>，收到 {other:?}"
            ))),
        },
        other => Err(WasmError::InvalidValue(format!(
            "body 期望 option<list<u8>>，收到 {other:?}"
        ))),
    }
}

pub fn file_slice_to_val(s: FileSlice) -> Val {
    Val::Record(vec![
        ("path".into(), Val::String(s.path)),
        ("start-line".into(), Val::U32(s.start_line)),
        ("end-line".into(), Val::U32(s.end_line)),
        ("content".into(), Val::String(s.content)),
    ])
}

pub fn result_unit_to_val(r: Result<(), String>) -> Val {
    match r {
        Ok(()) => Val::Result(Ok(None)),
        Err(e) => Val::Result(Err(Some(Box::new(Val::String(e))))),
    }
}

pub fn result_string_to_val(r: Result<String, String>) -> Val {
    match r {
        Ok(s) => Val::Result(Ok(Some(Box::new(Val::String(s))))),
        Err(e) => Val::Result(Err(Some(Box::new(Val::String(e))))),
    }
}

pub fn opt_string_to_val(o: Option<String>) -> Val {
    Val::Option(o.map(|s| Box::new(Val::String(s))))
}

pub fn tool_call_to_val(c: &ToolCall) -> Val {
    Val::Record(vec![
        ("name".into(), Val::String(c.name.clone())),
        (
            "arguments-json".into(),
            Val::String(c.arguments_json.clone()),
        ),
        ("call-id".into(), Val::String(c.call_id.clone())),
    ])
}

pub fn val_to_tool_output(v: &Val, max_bytes: usize) -> Result<ToolOutput, WasmError> {
    let Val::Record(fields) = v else {
        return Err(WasmError::InvalidValue("tool-output 期望 record".into()));
    };
    let mut content = None;
    let mut is_error = None;
    let mut ui_card_json = None;
    for (k, fv) in fields {
        match k.as_str() {
            "content" => content = Some(expect_string(fv, "tool-output.content")?),
            "is-error" => is_error = Some(expect_bool(fv, "tool-output.is-error")?),
            "ui-card-json" => {
                ui_card_json = Some(expect_opt_string(fv, "tool-output.ui-card-json")?)
            }
            _ => {}
        }
    }
    let content = content.ok_or_else(|| WasmError::InvalidValue("缺少 content".into()))?;
    if content.len() > max_bytes {
        return Err(WasmError::HostRejected(format!(
            "tool-output.content 过大：{} > {max_bytes}",
            content.len()
        )));
    }
    Ok(ToolOutput {
        content,
        is_error: is_error.unwrap_or(false),
        ui_card_json: ui_card_json.flatten(),
    })
}

pub fn hook_event_to_val(ev: &HookEvent) -> Val {
    Val::Record(vec![
        ("kind".into(), Val::String(ev.kind.clone())),
        ("payload-json".into(), Val::String(ev.payload_json.clone())),
    ])
}

pub fn val_to_hook_decision(v: &Val) -> Result<HookDecision, WasmError> {
    let Val::Record(fields) = v else {
        return Err(WasmError::InvalidValue("hook-decision 期望 record".into()));
    };
    let mut decision = None;
    let mut reason = None;
    let mut updated_input_json = None;
    let mut additional_context = None;
    for (k, fv) in fields {
        match k.as_str() {
            "decision" => decision = Some(expect_string(fv, "hook-decision.decision")?),
            "reason" => reason = Some(expect_opt_string(fv, "hook-decision.reason")?),
            "updated-input-json" => {
                updated_input_json =
                    Some(expect_opt_string(fv, "hook-decision.updated-input-json")?)
            }
            "additional-context" => {
                additional_context =
                    Some(expect_opt_string(fv, "hook-decision.additional-context")?)
            }
            _ => {}
        }
    }
    Ok(HookDecision {
        decision: decision.ok_or_else(|| WasmError::InvalidValue("缺少 decision".into()))?,
        reason: reason.flatten(),
        updated_input_json: updated_input_json.flatten(),
        additional_context: additional_context.flatten(),
    })
}

pub fn host_event_to_val(ev: &HostEvent) -> Val {
    Val::Record(vec![
        ("kind".into(), Val::String(ev.kind.clone())),
        ("timestamp-ms".into(), Val::U64(ev.timestamp_ms)),
        ("payload-json".into(), Val::String(ev.payload_json.clone())),
    ])
}

pub fn kv_to_val(kv: &Kv) -> Val {
    Val::Record(vec![
        ("key".into(), Val::String(kv.key.clone())),
        ("value".into(), Val::String(kv.value.clone())),
    ])
}

pub fn ui_action_to_val(act: &UiActionPayload) -> Val {
    Val::Record(vec![
        ("view-id".into(), Val::String(act.view_id.clone())),
        ("revision".into(), Val::U64(act.revision)),
        ("request-id".into(), Val::String(act.request_id.clone())),
        ("action-id".into(), Val::String(act.action_id.clone())),
        (
            "form-values".into(),
            Val::List(act.form_values.iter().map(kv_to_val).collect()),
        ),
        (
            "selected-ids".into(),
            Val::List(
                act.selected_ids
                    .iter()
                    .map(|s| Val::String(s.clone()))
                    .collect(),
            ),
        ),
    ])
}

pub fn unwrap_result_val<'a>(v: &'a Val, ctx: &str) -> Result<&'a Option<Box<Val>>, WasmError> {
    match v {
        Val::Result(Ok(inner)) => Ok(inner),
        Val::Result(Err(Some(err))) => Err(WasmError::HostRejected(format!(
            "{ctx}: {}",
            expect_string(err, ctx).unwrap_or_else(|_| format!("{err:?}"))
        ))),
        Val::Result(Err(None)) => Err(WasmError::HostRejected(format!("{ctx}: 插件返回错误"))),
        other => Err(WasmError::InvalidValue(format!(
            "{ctx} 期望 result，收到 {other:?}"
        ))),
    }
}
