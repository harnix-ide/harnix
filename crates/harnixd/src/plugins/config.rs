//! 仅解析插件自己的配置。宿主信任、权限和凭据不进入这些文件。
use super::PluginError;
use serde_json::{Value, json};
#[derive(Clone)]
pub struct ConfigInput {
    pub level: String,
    pub path: String,
    pub config: Value,
}
fn invalid(message: impl Into<String>) -> PluginError {
    PluginError::new("INVALID_CONFIG", message)
}
fn inspect(v: &Value, schema: bool, path: &str) -> Result<(), PluginError> {
    match v {
        Value::Object(o) => {
            for (k, v) in o {
                let field = format!("{path}/{k}");
                if schema {
                    if matches!(k.as_str(), "$ref" | "$dynamicRef" | "$recursiveRef")
                        && !v.as_str().is_some_and(|v| v.starts_with('#'))
                    {
                        return Err(invalid(format!("{field} 禁止引用外部文件或网址")));
                    }
                } else {
                    let k = k.to_ascii_lowercase().replace(['-', '_'], "");
                    if matches!(
                        k.as_str(),
                        "dev"
                            | "devmode"
                            | "development"
                            | "developer"
                            | "enabled"
                            | "enable"
                            | "policy"
                            | "permissions"
                            | "grants"
                            | "grant"
                            | "credential"
                            | "credentials"
                            | "token"
                            | "secret"
                            | "password"
                            | "apikey"
                            | "trustedkeys"
                            | "require signature"
                            | "requiresignature"
                            | "trust"
                            | "capabilities"
                    ) {
                        return Err(invalid(format!("{field} 不允许写入插件配置")));
                    }
                }
                inspect(v, schema, &field)?
            }
        }
        Value::Array(a) => {
            for (i, v) in a.iter().enumerate() {
                inspect(v, schema, &format!("{path}/{i}"))?
            }
        }
        _ => {}
    }
    Ok(())
}
fn merge(base: &mut Value, patch: &Value) {
    if let (Value::Object(b), Value::Object(p)) = (&mut *base, patch) {
        for (k, v) in p {
            merge(b.entry(k).or_insert(Value::Null), v)
        }
    } else {
        *base = patch.clone()
    }
}
pub fn resolve_plugin_config(schema: &Value, layers: &[ConfigInput]) -> Result<Value, PluginError> {
    inspect(schema, true, "schema")?;
    let validator = jsonschema::validator_for(schema).map_err(|_| invalid("配置 Schema 无效"))?;
    let mut result = json!({});
    let rank = |s: &str| match s {
        "user" => 0,
        "project" => 1,
        "workspace" => 2,
        _ => 3,
    };
    let mut sorted = layers.iter().collect::<Vec<_>>();
    sorted.sort_by_key(|x| rank(&x.level));
    for input in sorted {
        let label = format!("{} {}", input.level, input.path);
        if rank(&input.level) > 2 || !input.config.is_object() {
            return Err(invalid(label));
        }
        inspect(&input.config, false, &label)?;
        validator
            .validate(&input.config)
            .map_err(|e| invalid(format!("{label} {} 字段格式无效", e.instance_path())))?;
        merge(&mut result, &input.config);
    }
    validator
        .validate(&result)
        .map_err(|e| invalid(format!("合并后 {} 字段格式无效", e.instance_path())))?;
    Ok(result)
}
