//! 仅解析插件自己的配置。宿主信任、权限和凭据不进入这些文件。
use super::PluginError;
use serde_json::{Value, json};
use std::{fs, path::Path};
#[derive(Clone)]
pub struct ConfigInput {
    pub level: String,
    pub path: String,
    pub config: Value,
}
fn read_json_object(file: &Path, label: &str) -> Result<Option<Value>, PluginError> {
    let bytes = match fs::read(file) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(invalid(format!("{label} 读取失败: {e}"))),
    };
    harnix_plugin::manifest::check_json_duplicate_keys(&bytes, label)
        .map_err(|d| invalid(format!("{label} 存在重复键: {}", d[0])))?;
    let val: Value =
        serde_json::from_slice(&bytes).map_err(|e| invalid(format!("{label} JSON 无效: {e}")))?;
    if !val.is_object() {
        return Err(invalid(format!("{label} 顶层必须是 JSON 对象")));
    }
    Ok(Some(val))
}
/// 读取用户级、项目级与可选工作区级配置层，供 `resolve_plugin_config` 统一校验与合并。
pub fn load_plugin_config_layers(
    home: &Path,
    workspace_root: &Path,
    plugin_id: &str,
    workspace_override: Option<Value>,
) -> Result<Vec<ConfigInput>, PluginError> {
    let mut layers = Vec::new();
    let user_file = home.join("plugins/config.json");
    if let Some(root) = read_json_object(&user_file, "user plugins/config.json")?
        && let Some(cfg) = root.get(plugin_id)
    {
        layers.push(ConfigInput {
            level: "user".into(),
            path: user_file.display().to_string(),
            config: cfg.clone(),
        });
    }
    let proj_file = workspace_root.join(".harnix/plugins.json");
    if proj_file.try_exists().unwrap_or(false) {
        let canon_ws = workspace_root
            .canonicalize()
            .map_err(|e| invalid(format!("无法解析工作区目录: {e}")))?;
        let canon_proj = proj_file
            .canonicalize()
            .map_err(|e| invalid(format!("无法解析项目配置文件: {e}")))?;
        if !canon_proj.starts_with(&canon_ws) {
            return Err(invalid("project .harnix/plugins.json 不允许指向工作区外"));
        }
        if let Some(root) = read_json_object(&canon_proj, "project .harnix/plugins.json")?
            && let Some(cfg) = root.get("config").and_then(|c| c.get(plugin_id))
        {
            layers.push(ConfigInput {
                level: "project".into(),
                path: proj_file.display().to_string(),
                config: cfg.clone(),
            });
        }
    }
    if let Some(cfg) = workspace_override {
        layers.push(ConfigInput {
            level: "workspace".into(),
            path: "workspace".into(),
            config: cfg,
        });
    }
    Ok(layers)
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
pub(super) fn validate_schema(schema: &Value) -> Result<jsonschema::Validator, PluginError> {
    inspect(schema, true, "schema")?;
    jsonschema::validator_for(schema).map_err(|_| invalid("Schema 无效"))
}
pub fn resolve_plugin_config(schema: &Value, layers: &[ConfigInput]) -> Result<Value, PluginError> {
    let validator = validate_schema(schema)?;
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
