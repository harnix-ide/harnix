//! 结构化输出（JSON Schema）解析、校验与自动纠偏辅助。
//! 对标 Claude Code `--json-schema` 与 Codex `--output-schema`，用于 Headless/CI 流水线可靠消费 Agent 结果。

use serde_json::Value;

/// 收集文本中可能存在的 JSON 候选（按裸 JSON -> Markdown 代码围栏 -> `{`/`[` 流式扫描的顺序）。
fn collect_json_candidates(raw: &str) -> Vec<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        out.push(v);
        return out;
    }
    // 1. 提取 Markdown 代码围栏中的 JSON
    let mut search = trimmed;
    while let Some(start) = search.find("```") {
        let after_ticks = &search[start + 3..];
        let body_start = after_ticks.find('\n').map(|i| i + 1).unwrap_or(0);
        let rest = &after_ticks[body_start..];
        if let Some(end) = rest.find("```") {
            let candidate = rest[..end].trim();
            if let Ok(v) = serde_json::from_str::<Value>(candidate) {
                out.push(v);
            }
            search = &rest[end + 3..];
        } else {
            break;
        }
    }
    // 2. 扫描 `{` / `[` 起始位置，提取语法完整的 JSON 对象/数组
    for (idx, ch) in trimmed.char_indices() {
        if matches!(ch, '{' | '[') {
            let mut stream =
                serde_json::Deserializer::from_str(&trimmed[idx..]).into_iter::<Value>();
            if let Some(Ok(val)) = stream.next() {
                out.push(val);
            }
        }
    }
    out
}

/// 从模型最终文本中提取首个合法 JSON 值（兼容裸 JSON、```json 代码块、以及前后带简短解释的正文）。
pub fn extract_json_value_from_text(raw: &str) -> Result<Value, String> {
    if raw.trim().is_empty() {
        return Err("模型输出为空，无法解析 JSON".to_string());
    }
    collect_json_candidates(raw)
        .into_iter()
        .next()
        .ok_or_else(|| "无法从模型最终回复中提取合法 JSON".to_string())
}

/// 提取并按目标 Schema 校验 JSON：当正文中出现多个合法 JSON 片段（如解释里的 `[1, 2]`）时，
/// 优先选用能通过 Schema 校验的候选；若都不通过则返回最后一个顶层对象的错误详情以便纠偏。
pub fn extract_and_validate_json_for_schema(
    raw: &str,
    schema: &Value,
) -> Result<Value, Vec<String>> {
    if raw.trim().is_empty() {
        return Err(vec!["模型输出为空，无法解析 JSON".to_string()]);
    }
    let candidates = collect_json_candidates(raw);
    if candidates.is_empty() {
        return Err(vec!["无法从模型最终回复中提取合法 JSON".to_string()]);
    }
    let mut best_err: Option<Vec<String>> = None;
    for val in candidates {
        match validate_json_against_schema(&val, schema) {
            Ok(()) => return Ok(val),
            Err(errs) => {
                if best_err.as_ref().is_none_or(|prev| errs.len() < prev.len()) {
                    best_err = Some(errs);
                }
            }
        }
    }
    Err(best_err.unwrap_or_else(|| vec!["无法匹配目标 JSON Schema".to_string()]))
}

/// 轻量级 JSON Schema 校验器（覆盖 `type`/`required`/`properties`/`additionalProperties`/`items`/`enum`/`const`/`$ref`/`allOf`/`anyOf`/`oneOf`/`minLength`/`maxLength`/`minimum`/`maximum`/`exclusiveMinimum`/`exclusiveMaximum`/`minItems`/`maxItems`）。
pub fn validate_json_against_schema(value: &Value, schema: &Value) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    validate_node(value, schema, schema, "$", 0, &mut errors);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn resolve_local_ref<'a>(root: &'a Value, ref_str: &str) -> Option<&'a Value> {
    let pointer = ref_str.strip_prefix('#')?;
    if pointer.is_empty() {
        return Some(root);
    }
    root.pointer(pointer)
}

fn validate_node(
    value: &Value,
    schema: &Value,
    root: &Value,
    path: &str,
    depth: usize,
    errors: &mut Vec<String>,
) {
    if depth > 32 {
        errors.push(format!("{path}: Schema $ref 递归深度超限"));
        return;
    }
    let Some(obj) = schema.as_object() else {
        return;
    };

    if let Some(ref_str) = obj.get("$ref").and_then(Value::as_str) {
        if let Some(target) = resolve_local_ref(root, ref_str) {
            validate_node(value, target, root, path, depth + 1, errors);
        } else {
            errors.push(format!("{path}: 无法解析本地 $ref `{ref_str}`"));
            return;
        }
    }

    if let Some(expected_const) = obj.get("const")
        && value != expected_const
    {
        errors.push(format!("{path}: 值必须等于 {expected_const}"));
        return;
    }

    if let Some(enum_vals) = obj.get("enum").and_then(Value::as_array)
        && !enum_vals.iter().any(|allowed| allowed == value)
    {
        errors.push(format!("{path}: 值不在允许枚举集合内"));
        return;
    }

    if let Some(all_of) = obj.get("allOf").and_then(Value::as_array) {
        for sub in all_of {
            validate_node(value, sub, root, path, depth + 1, errors);
        }
    }

    if let Some(any_of) = obj.get("anyOf").and_then(Value::as_array)
        && !any_of.is_empty()
    {
        let matched = any_of.iter().any(|sub| {
            let mut sub_errs = Vec::new();
            validate_node(value, sub, root, path, depth + 1, &mut sub_errs);
            sub_errs.is_empty()
        });
        if !matched {
            errors.push(format!("{path}: 不符合 anyOf 任一候选子约束"));
            return;
        }
    }

    if let Some(one_of) = obj.get("oneOf").and_then(Value::as_array)
        && !one_of.is_empty()
    {
        let matched_count = one_of
            .iter()
            .filter(|sub| {
                let mut sub_errs = Vec::new();
                validate_node(value, sub, root, path, depth + 1, &mut sub_errs);
                sub_errs.is_empty()
            })
            .count();
        if matched_count != 1 {
            errors.push(format!(
                "{path}: 必须恰好匹配 oneOf 中的 1 个子约束（实际匹配 {matched_count} 个）"
            ));
            return;
        }
    }

    if let Some(ty) = obj.get("type") {
        let matched = match ty {
            Value::String(s) => value_matches_type(value, s),
            Value::Array(arr) => arr
                .iter()
                .filter_map(Value::as_str)
                .any(|s| value_matches_type(value, s)),
            _ => true,
        };
        if !matched {
            errors.push(format!(
                "{path}: 类型不匹配，期望 {ty}，实际为 {}",
                json_type_name(value)
            ));
            return;
        }
    }

    match value {
        Value::Object(map) => {
            if let Some(req) = obj.get("required").and_then(Value::as_array) {
                for key in req.iter().filter_map(Value::as_str) {
                    if !map.contains_key(key) {
                        errors.push(format!("{path}.{key}: 缺少必填字段"));
                    }
                }
            }
            let props = obj.get("properties").and_then(Value::as_object);
            let additional = obj.get("additionalProperties");
            for (k, v) in map {
                let child_path = format!("{path}.{k}");
                if let Some(p_schema) = props.and_then(|p| p.get(k)) {
                    validate_node(v, p_schema, root, &child_path, depth + 1, errors);
                } else if let Some(add_schema) = additional {
                    if add_schema.as_bool() == Some(false) {
                        errors.push(format!("{child_path}: 不允许未声明的额外字段"));
                    } else if add_schema.is_object() {
                        validate_node(v, add_schema, root, &child_path, depth + 1, errors);
                    }
                }
            }
        }
        Value::Array(items) => {
            if let Some(min_i) = obj.get("minItems").and_then(Value::as_u64)
                && (items.len() as u64) < min_i
            {
                errors.push(format!("{path}: 数组长度不能小于 {min_i}"));
            }
            if let Some(max_i) = obj.get("maxItems").and_then(Value::as_u64)
                && (items.len() as u64) > max_i
            {
                errors.push(format!("{path}: 数组长度不能超过 {max_i}"));
            }
            if let Some(item_schema) = obj.get("items") {
                for (idx, item) in items.iter().enumerate() {
                    validate_node(
                        item,
                        item_schema,
                        root,
                        &format!("{path}[{idx}]"),
                        depth + 1,
                        errors,
                    );
                }
            }
        }
        Value::String(s) => {
            let char_len = s.chars().count() as u64;
            if let Some(min_l) = obj.get("minLength").and_then(Value::as_u64)
                && char_len < min_l
            {
                errors.push(format!("{path}: 字符串长度不能小于 {min_l}"));
            }
            if let Some(max_l) = obj.get("maxLength").and_then(Value::as_u64)
                && char_len > max_l
            {
                errors.push(format!("{path}: 字符串长度不能超过 {max_l}"));
            }
        }
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                if let Some(min_v) = obj.get("minimum").and_then(Value::as_f64)
                    && f < min_v
                {
                    errors.push(format!("{path}: 数值不能小于 {min_v}"));
                }
                if let Some(max_v) = obj.get("maximum").and_then(Value::as_f64)
                    && f > max_v
                {
                    errors.push(format!("{path}: 数值不能大于 {max_v}"));
                }
                if let Some(ex_min) = obj.get("exclusiveMinimum").and_then(Value::as_f64)
                    && f <= ex_min
                {
                    errors.push(format!("{path}: 数值必须严格大于 {ex_min}"));
                }
                if let Some(ex_max) = obj.get("exclusiveMaximum").and_then(Value::as_f64)
                    && f >= ex_max
                {
                    errors.push(format!("{path}: 数值必须严格小于 {ex_max}"));
                }
            }
        }
        Value::Bool(_) | Value::Null => {}
    }
}

fn value_matches_type(value: &Value, expected: &str) -> bool {
    match expected {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "integer" => {
            value.is_i64()
                || value.is_u64()
                || value
                    .as_f64()
                    .is_some_and(|f| f.is_finite() && f.fract() == 0.0)
        }
        _ => true,
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// 生成注入到对话末尾的结构化输出约束说明。
pub fn format_schema_instruction(schema: &Value) -> String {
    let pretty = serde_json::to_string_pretty(schema).unwrap_or_else(|_| schema.to_string());
    format!(
        "\n\n<structured_output_requirement>\n任务完成时，你的最终回复必须且只能是一个合法 JSON（不要在前后加额外说明文字），并严格符合以下 JSON Schema：\n```json\n{pretty}\n```\n</structured_output_requirement>"
    )
}

/// 生成结构化输出校验失败后的自动纠偏提示。
pub fn format_schema_repair_nudge(errors: &[String], schema: &Value) -> String {
    let err_list = errors
        .iter()
        .take(8)
        .map(|e| format!("- {e}"))
        .collect::<Vec<_>>()
        .join("\n");
    let compact = serde_json::to_string(schema).unwrap_or_else(|_| schema.to_string());
    format!(
        "[结构化输出校验未通过]\n你的上一条最终回复未满足要求的 JSON Schema：\n{err_list}\n\n请不要重新执行工具，直接输出一个严格符合该 Schema 的纯 JSON：\n{compact}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extract_and_validate_json_schema_subset() {
        let schema = json!({
            "type": "object",
            "required": ["ok", "issues"],
            "additionalProperties": false,
            "properties": {
                "ok": { "type": "boolean" },
                "score": { "type": "integer", "minimum": 0, "maximum": 100 },
                "issues": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "required": ["severity", "file"],
                        "properties": {
                            "severity": { "type": "string", "enum": ["P0", "P1", "P2"] },
                            "file": { "type": "string", "minLength": 1 }
                        }
                    }
                }
            }
        });

        let fenced = "以下是审查结论：\n```json\n{\"ok\": true, \"score\": 95, \"issues\": [{\"severity\": \"P1\", \"file\": \"src/lib.rs\"}]}\n```";
        let val = extract_json_value_from_text(fenced).unwrap();
        assert!(validate_json_against_schema(&val, &schema).is_ok());

        let noisy = "注意 {foo} 不是 JSON，真正输出：{\"ok\": true, \"issues\": []} 结束";
        let noisy_val = extract_json_value_from_text(noisy).unwrap();
        assert!(validate_json_against_schema(&noisy_val, &schema).is_ok());

        // 前文含合法 JSON 片段 [1, 2]，仍能准确挑出符合 Schema 的对象
        let multi_json = "我核查了 [1, 2] 两个文件，最终结论：{\"ok\": true, \"issues\": []}";
        let picked = extract_and_validate_json_for_schema(multi_json, &schema).unwrap();
        assert_eq!(picked, json!({"ok": true, "issues": []}));

        let bad = json!({
            "ok": "yes",
            "extra": 1,
            "issues": [{"severity": "P9", "file": ""}]
        });
        let errs = validate_json_against_schema(&bad, &schema).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("$.ok")));
        assert!(errs.iter().any(|e| e.contains("$.extra")));
        assert!(errs.iter().any(|e| e.contains("$.issues[0].severity")));
        assert!(errs.iter().any(|e| e.contains("$.issues[0].file")));

        // anyOf + $ref + allOf（常见于 Pydantic / schemars / Zod）
        let ref_schema = json!({
            "$defs": {
                "Item": {
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "integer", "exclusiveMinimum": 0 }
                    }
                }
            },
            "type": "object",
            "required": ["note", "item"],
            "properties": {
                "note": { "anyOf": [{ "type": "string" }, { "type": "null" }] },
                "item": { "allOf": [{ "$ref": "#/$defs/Item" }] }
            }
        });
        assert!(
            validate_json_against_schema(&json!({"note": null, "item": {"id": 1}}), &ref_schema)
                .is_ok()
        );
        assert!(
            validate_json_against_schema(&json!({"note": "ok", "item": {"id": 0}}), &ref_schema)
                .is_err()
        );
    }
}
