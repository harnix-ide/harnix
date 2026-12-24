//! 供应商连接：查找、地址规范化、凭据优先级和旧配置内存迁移。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use harnix_workspace::config::{AgentConfig, ProviderConnectionConfig};

use crate::provider::{ProviderPreset, ResolvedCredential, find_preset, preset_providers};

/// 按编号精确查找连接与预设类型；未知类型按 custom 预设处理。
pub fn find_connection<'a>(
    connections: &'a [ProviderConnectionConfig],
    id: &str,
) -> Option<(&'a ProviderConnectionConfig, ProviderPreset)> {
    let conn = connections.iter().find(|c| c.id == id)?;
    let preset = find_preset(&conn.kind)
        .or_else(|| find_preset("custom"))
        .expect("custom preset exists");
    Some((conn, preset))
}

/// 规范化接口地址：去首尾空白，协议和域名小写，去掉末尾多余的 `/`。
pub fn normalize_base_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lowered = match trimmed.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = match rest.find('/') {
                Some(idx) => (&rest[..idx], &rest[idx..]),
                None => (rest, ""),
            };
            format!(
                "{}://{}{}",
                scheme.to_ascii_lowercase(),
                authority.to_ascii_lowercase(),
                path
            )
        }
        None => trimmed.to_string(),
    };
    lowered.trim_end_matches('/').to_string()
}

fn kind_default_base_url(preset: &ProviderPreset) -> String {
    normalize_base_url(preset.default_base_url)
}

/// 连接的有效地址：显式地址优先，否则用类型默认地址。
pub fn effective_base_url(conn: &ProviderConnectionConfig) -> String {
    let explicit = conn.base_url.as_deref().map(str::trim).unwrap_or("");
    if !explicit.is_empty() {
        return normalize_base_url(explicit);
    }
    let preset = find_preset(&conn.kind)
        .or_else(|| find_preset("custom"))
        .expect("custom preset exists");
    kind_default_base_url(&preset)
}

/// 进程内凭据快照，避免运行时反复读文件，也便于测试注入环境变量。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CredentialSnapshot {
    pub saved: BTreeMap<String, String>,
    pub env: BTreeMap<String, String>,
}

impl CredentialSnapshot {
    /// 文件不存在返回空映射；存在但读取或解析失败必须报错，不能当成没有密钥。
    pub fn load(credentials_path: Option<&Path>) -> Result<Self, String> {
        let mut saved = BTreeMap::new();
        if let Some(path) = credentials_path
            && path.exists()
        {
            let raw = fs::read_to_string(path).map_err(|err| format!("凭据文件不可读: {err}"))?;
            saved = serde_json::from_str::<BTreeMap<String, String>>(&raw)
                .map_err(|err| format!("凭据文件不可读: {err}"))?;
        }
        let mut env = BTreeMap::new();
        for preset in preset_providers() {
            if preset.api_key_env.is_empty() {
                continue;
            }
            if let Ok(value) = std::env::var(preset.api_key_env) {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    env.insert(preset.api_key_env.to_string(), trimmed.to_string());
                }
            }
        }
        Ok(Self { saved, env })
    }

    pub fn with_values(saved: BTreeMap<String, String>, env: BTreeMap<String, String>) -> Self {
        Self { saved, env }
    }
}

/// 按连接解析可用密钥：地址匹配的保存密钥优先，其次仅默认地址回退环境变量。
pub fn resolve_connection_credential(
    conn: &ProviderConnectionConfig,
    creds: &CredentialSnapshot,
) -> ResolvedCredential {
    let effective = effective_base_url(conn);
    let bound = conn
        .credential_base_url
        .as_deref()
        .map(normalize_base_url)
        .unwrap_or_default();
    if !bound.is_empty()
        && bound == effective
        && let Some(key) = creds.saved.get(&conn.id)
    {
        let key = key.trim();
        if !key.is_empty() {
            return ResolvedCredential {
                api_key: key.to_string(),
                source: "credentials".to_string(),
            };
        }
    }
    let preset = find_preset(&conn.kind)
        .or_else(|| find_preset("custom"))
        .expect("custom preset exists");
    if !preset.api_key_env.is_empty()
        && effective == kind_default_base_url(&preset)
        && let Some(key) = creds.env.get(preset.api_key_env)
    {
        let key = key.trim();
        if !key.is_empty() {
            return ResolvedCredential {
                api_key: key.to_string(),
                source: format!("env:{}", preset.api_key_env),
            };
        }
    }
    ResolvedCredential {
        api_key: String::new(),
        source: "none".to_string(),
    }
}

/// 返回是否有有效密钥及来源标签，不暴露明文。
pub fn connection_credential_status(
    conn: &ProviderConnectionConfig,
    creds: &CredentialSnapshot,
) -> (bool, String) {
    let resolved = resolve_connection_credential(conn, creds);
    (!resolved.api_key.is_empty(), resolved.source)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationResult {
    pub connections: Vec<ProviderConnectionConfig>,
    pub notices: Vec<String>,
}

/// 迁移写回后继续提示尚未处理的“仅环境变量 + 非默认地址”旧供应商，直到用户重新添加同地址连接。
fn pending_legacy_env_only_notices(
    agent_cfg: &AgentConfig,
    creds: &CredentialSnapshot,
    connections: &[ProviderConnectionConfig],
) -> Vec<String> {
    let mut legacy_ids: BTreeSet<String> = agent_cfg.provider_base_urls.keys().cloned().collect();
    let default_provider = agent_cfg.default_provider.trim();
    if !default_provider.is_empty() && !default_provider.eq_ignore_ascii_case("auto") {
        legacy_ids.insert(default_provider.to_string());
    }
    let custom_preset = find_preset("custom").expect("custom preset exists");
    let mut notices = Vec::new();
    for legacy_id in legacy_ids {
        let preset_for_id = find_preset(&legacy_id);
        let kind_preset = preset_for_id.as_ref().unwrap_or(&custom_preset);
        let default_url = normalize_base_url(kind_preset.default_base_url);
        let raw_url = agent_cfg
            .provider_base_urls
            .get(&legacy_id)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if legacy_id == default_provider {
                    agent_cfg
                        .base_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                } else {
                    None
                }
            })
            .unwrap_or_else(|| default_url.clone());
        let effective = normalize_base_url(&raw_url);
        if effective == default_url || kind_preset.api_key_env.is_empty() {
            continue;
        }
        // 旧编号已有对应连接、已有同类型连接，或已重新添加同地址/同名自定义连接，
        // 说明用户已处理过该供应商；旧字段仍保留但不再参与解析，不能据此反复报警。
        let already_handled = connections.iter().any(|conn| {
            if conn.id == legacy_id {
                return true;
            }
            if let Some(preset) = &preset_for_id {
                conn.kind == preset.id
            } else {
                conn.kind == "custom"
                    && (conn.display_name.trim().eq_ignore_ascii_case(&legacy_id)
                        || normalize_base_url(&effective_base_url(conn)) == effective)
            }
        });
        if already_handled {
            continue;
        }
        let has_saved = creds
            .saved
            .get(&legacy_id)
            .is_some_and(|v| !v.trim().is_empty());
        let has_env = creds
            .env
            .get(kind_preset.api_key_env)
            .is_some_and(|v| !v.trim().is_empty());
        if has_saved || !has_env {
            continue;
        }
        notices.push(format!(
            "供应商 {legacy_id} 使用非默认地址 {effective}，只有环境变量密钥；请重新添加供应商连接并填写 API Key，或改回默认地址"
        ));
    }
    notices
}

/// 纯函数迁移：只读配置和凭据快照，不写任何文件。
pub fn resolve_provider_connections(
    agent_cfg: &AgentConfig,
    creds: &CredentialSnapshot,
) -> MigrationResult {
    if let Some(connections) = &agent_cfg.provider_connections {
        return MigrationResult {
            connections: connections.clone(),
            notices: pending_legacy_env_only_notices(agent_cfg, creds, connections),
        };
    }

    let mut legacy_ids: BTreeSet<String> = BTreeSet::new();
    for (id, key) in &creds.saved {
        if !key.trim().is_empty() {
            legacy_ids.insert(id.clone());
        }
    }
    for id in agent_cfg.provider_base_urls.keys() {
        legacy_ids.insert(id.clone());
    }
    let default_provider = agent_cfg.default_provider.trim();
    if !default_provider.is_empty() && !default_provider.eq_ignore_ascii_case("auto") {
        legacy_ids.insert(default_provider.to_string());
    }
    for preset in preset_providers() {
        if preset.api_key_env.is_empty() {
            continue;
        }
        if creds
            .env
            .get(preset.api_key_env)
            .is_some_and(|v| !v.trim().is_empty())
        {
            legacy_ids.insert(preset.id.to_string());
        }
    }

    let presets = preset_providers();
    let mut ordered: Vec<String> = presets
        .iter()
        .filter(|p| legacy_ids.contains(p.id))
        .map(|p| p.id.to_string())
        .collect();
    let mut extras: Vec<String> = legacy_ids
        .into_iter()
        .filter(|id| !presets.iter().any(|p| p.id == id))
        .collect();
    extras.sort();
    ordered.extend(extras);

    let mut connections = Vec::new();
    let mut notices = Vec::new();
    for legacy_id in ordered {
        let preset_for_id = find_preset(&legacy_id);
        let (kind, display_name, default_url) = match preset_for_id {
            Some(preset) => (
                preset.id.to_string(),
                preset.display_name.to_string(),
                normalize_base_url(preset.default_base_url),
            ),
            None => (
                "custom".to_string(),
                legacy_id.clone(),
                normalize_base_url(
                    find_preset("custom")
                        .expect("custom preset exists")
                        .default_base_url,
                ),
            ),
        };
        let raw_url = agent_cfg
            .provider_base_urls
            .get(&legacy_id)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if legacy_id == default_provider {
                    agent_cfg
                        .base_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                } else {
                    None
                }
            })
            .unwrap_or_else(|| default_url.clone());
        let effective = normalize_base_url(&raw_url);
        let has_saved = creds
            .saved
            .get(&legacy_id)
            .is_some_and(|v| !v.trim().is_empty());
        let kind_preset = find_preset(&kind)
            .or_else(|| find_preset("custom"))
            .unwrap();
        let has_env = !kind_preset.api_key_env.is_empty()
            && creds
                .env
                .get(kind_preset.api_key_env)
                .is_some_and(|v| !v.trim().is_empty());
        if !has_saved && effective != default_url && has_env {
            notices.push(format!(
                "供应商 {legacy_id} 使用非默认地址 {effective}，只有环境变量密钥；请重新添加供应商连接并填写 API Key，或改回默认地址"
            ));
            continue;
        }
        let stored_base_url = if effective == default_url {
            None
        } else {
            Some(effective.clone())
        };
        let credential_base_url = if has_saved { Some(effective) } else { None };
        connections.push(ProviderConnectionConfig {
            id: legacy_id,
            kind,
            display_name,
            base_url: stored_base_url,
            credential_base_url,
        });
    }
    MigrationResult {
        connections,
        notices,
    }
}

/// 严格读取凭据快照后再迁移或返回现有连接；不在本函数写配置或凭据。
pub fn load_and_resolve_provider_connections(
    user_dir: &Path,
    agent_cfg: &AgentConfig,
) -> Result<MigrationResult, String> {
    let creds = CredentialSnapshot::load(Some(&user_dir.join("credentials.json")))?;
    Ok(resolve_provider_connections(agent_cfg, &creds))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn con(
        id: &str,
        kind: &str,
        display_name: Option<String>,
        base_url: Option<&str>,
    ) -> ProviderConnectionConfig {
        ProviderConnectionConfig {
            id: id.to_string(),
            kind: kind.to_string(),
            display_name: display_name.unwrap_or_else(|| id.to_string()),
            base_url: base_url.map(str::to_string),
            credential_base_url: base_url
                .map(normalize_base_url)
                .or_else(|| find_preset(kind).map(|p| normalize_base_url(p.default_base_url))),
        }
    }

    #[test]
    fn saved_key_wins_over_environment_for_same_kind_connections() {
        let oa = con(
            "openai-1",
            "openai",
            None,
            Some("https://api.openai.com/v1"),
        );
        let oa2 = con(
            "openai-2",
            "openai",
            None,
            Some("https://api.openai.com/v1"),
        );
        let oa3 = con(
            "openai-3",
            "openai",
            None,
            Some("https://api.openai.com/v1"),
        );
        let oa4 = con("openai-4", "openai", None, Some("https://proxy.example/v1"));
        let saved = BTreeMap::from([
            ("openai-1".into(), "sk-one".into()),
            ("openai-2".into(), "sk-two".into()),
        ]);
        let env = BTreeMap::from([("OPENAI_API_KEY".into(), "sk-env".into())]);
        let creds = CredentialSnapshot::with_values(saved, env);
        assert_eq!(resolve_connection_credential(&oa, &creds).api_key, "sk-one");
        assert_eq!(
            resolve_connection_credential(&oa2, &creds).api_key,
            "sk-two"
        );
        let third = resolve_connection_credential(&oa3, &creds);
        assert_eq!(third.api_key, "sk-env");
        assert_eq!(third.source, "env:OPENAI_API_KEY");
        let fourth = resolve_connection_credential(&oa4, &creds);
        assert!(fourth.api_key.is_empty());
        assert_eq!(fourth.source, "none");
    }

    #[test]
    fn corrupt_credentials_file_is_an_error_not_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        std::fs::write(&path, "{not json").unwrap();
        let err = CredentialSnapshot::load(Some(&path)).unwrap_err();
        assert!(err.contains("凭据文件不可读"));
        let cfg = AgentConfig {
            provider_connections: None,
            ..Default::default()
        };
        assert!(load_and_resolve_provider_connections(dir.path(), &cfg).is_err());
    }

    #[test]
    fn env_only_custom_address_is_not_migrated_and_has_notice() {
        let cfg = AgentConfig {
            provider_connections: None,
            default_provider: "deepseek".into(),
            provider_base_urls: [(
                "deepseek".to_string(),
                "https://proxy.example/v1".to_string(),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let creds = CredentialSnapshot::with_values(
            BTreeMap::new(),
            BTreeMap::from([("DEEPSEEK_API_KEY".into(), "sk-env".into())]),
        );
        let out = resolve_provider_connections(&cfg, &creds);
        assert!(out.connections.is_empty());
        assert!(
            out.notices
                .iter()
                .any(|n| n.contains("deepseek") && n.contains("proxy.example"))
        );
    }

    #[test]
    fn pending_env_only_notice_survives_migration_write_and_clears_when_readded() {
        let mut cfg = AgentConfig {
            provider_connections: None,
            default_provider: "deepseek".into(),
            provider_base_urls: [(
                "deepseek".to_string(),
                "https://proxy.example/v1".to_string(),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let creds = CredentialSnapshot::with_values(
            BTreeMap::new(),
            BTreeMap::from([("DEEPSEEK_API_KEY".into(), "sk-env".into())]),
        );
        let migrated = resolve_provider_connections(&cfg, &creds);
        assert!(!migrated.notices.is_empty());
        cfg.provider_connections = Some(migrated.connections);
        let after_save = resolve_provider_connections(&cfg, &creds);
        assert!(
            after_save
                .notices
                .iter()
                .any(|n| n.contains("deepseek") && n.contains("proxy.example")),
            "保存其他配置后迁移提示不应丢失"
        );
        cfg.provider_connections = Some(vec![ProviderConnectionConfig {
            id: "deepseek-1".into(),
            kind: "deepseek".into(),
            display_name: "DeepSeek".into(),
            base_url: Some("https://proxy.example/v1".into()),
            credential_base_url: Some("https://proxy.example/v1".into()),
        }]);
        assert!(
            resolve_provider_connections(&cfg, &creds)
                .notices
                .is_empty(),
            "重新添加同地址连接后提示应消失"
        );
    }

    #[test]
    fn pending_notice_is_not_recreated_after_migrated_connection_is_fixed() {
        let mut cfg = AgentConfig {
            provider_connections: None,
            default_provider: "deepseek".into(),
            provider_base_urls: [(
                "deepseek".to_string(),
                "https://proxy.example/v1".to_string(),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let saved_creds = CredentialSnapshot::with_values(
            BTreeMap::from([("deepseek".into(), "sk-saved".into())]),
            BTreeMap::new(),
        );
        let migrated = resolve_provider_connections(&cfg, &saved_creds);
        assert!(migrated.notices.is_empty());
        cfg.provider_connections = Some(migrated.connections);
        // 用户把迁移连接改回默认地址并清除旧保存密钥，此时环境变量生效，但旧地址表仍在。
        let conns = cfg.provider_connections.as_mut().unwrap();
        conns[0].base_url = None;
        conns[0].credential_base_url = None;
        let env_creds = CredentialSnapshot::with_values(
            BTreeMap::new(),
            BTreeMap::from([("DEEPSEEK_API_KEY".into(), "sk-env".into())]),
        );
        assert!(
            resolve_provider_connections(&cfg, &env_creds)
                .notices
                .is_empty(),
            "迁移连接已改回默认地址后不应凭残留旧字段重新报警"
        );
        // 用户重新添加同类型连接后再改地址，也不应重新弹出旧迁移提示。
        cfg.provider_connections = Some(vec![ProviderConnectionConfig {
            id: "deepseek-1".into(),
            kind: "deepseek".into(),
            display_name: "DeepSeek".into(),
            base_url: Some("https://other.example/v1".into()),
            credential_base_url: Some("https://other.example/v1".into()),
        }]);
        assert!(
            resolve_provider_connections(&cfg, &env_creds)
                .notices
                .is_empty()
        );
    }

    #[test]
    fn pending_notice_survives_for_non_preset_legacy_vendor() {
        let mut cfg = AgentConfig {
            provider_connections: None,
            default_provider: "openrouter".into(),
            provider_base_urls: [(
                "openrouter".to_string(),
                "https://openrouter.ai/api/v1".to_string(),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let creds = CredentialSnapshot::with_values(
            BTreeMap::new(),
            BTreeMap::from([("OPENAI_API_KEY".into(), "sk-env".into())]),
        );
        let migrated = resolve_provider_connections(&cfg, &creds);
        assert!(!migrated.connections.iter().any(|c| c.id == "openrouter"));
        assert!(
            migrated
                .notices
                .iter()
                .any(|n| n.contains("openrouter") && n.contains("openrouter.ai"))
        );
        cfg.provider_connections = Some(migrated.connections);
        let after_save = resolve_provider_connections(&cfg, &creds);
        assert!(
            after_save
                .notices
                .iter()
                .any(|n| n.contains("openrouter") && n.contains("openrouter.ai")),
            "非预设旧供应商的迁移提示也应在写回后保留"
        );
        cfg.provider_connections = Some(vec![ProviderConnectionConfig {
            id: "custom-1".into(),
            kind: "custom".into(),
            display_name: "OpenRouter".into(),
            base_url: Some("https://other.example/v1".into()),
            credential_base_url: Some("https://other.example/v1".into()),
        }]);
        assert!(
            resolve_provider_connections(&cfg, &creds)
                .notices
                .is_empty(),
            "用户重新添加同名自定义连接后提示应消失"
        );
    }

    #[test]
    fn some_empty_stays_empty_and_some_list_is_untouched() {
        let cfg = AgentConfig {
            provider_connections: Some(Vec::new()),
            ..Default::default()
        };
        let creds = CredentialSnapshot::with_values(
            BTreeMap::from([("deepseek".into(), "sk".into())]),
            BTreeMap::new(),
        );
        let out = resolve_provider_connections(&cfg, &creds);
        assert!(out.connections.is_empty());
        assert!(out.notices.is_empty());
    }

    #[test]
    fn migration_keeps_saved_keys_custom_ids_and_normalizes_urls() {
        let cfg = AgentConfig {
            provider_connections: None,
            default_provider: "deepseek".into(),
            base_url: Some(" https://API.DEEPSEEK.COM/ ".into()),
            provider_base_urls: [(
                "openrouter".to_string(),
                "https://openrouter.ai/api/v1/".to_string(),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let creds = CredentialSnapshot::with_values(
            BTreeMap::from([
                ("deepseek".into(), "sk-ds".into()),
                ("openrouter".into(), "sk-or".into()),
            ]),
            BTreeMap::new(),
        );
        let out = resolve_provider_connections(&cfg, &creds);
        assert_eq!(out.connections.len(), 2);
        let ds = out.connections.iter().find(|c| c.id == "deepseek").unwrap();
        assert_eq!(ds.kind, "deepseek");
        assert!(ds.base_url.is_none());
        assert_eq!(
            ds.credential_base_url.as_deref(),
            Some("https://api.deepseek.com")
        );
        let or = out
            .connections
            .iter()
            .find(|c| c.id == "openrouter")
            .unwrap();
        assert_eq!(or.kind, "custom");
        assert_eq!(or.display_name, "openrouter");
        assert_eq!(or.base_url.as_deref(), Some("https://openrouter.ai/api/v1"));
        assert_eq!(
            or.credential_base_url.as_deref(),
            Some("https://openrouter.ai/api/v1")
        );
    }

    #[test]
    fn default_address_env_provider_is_migrated() {
        let cfg = AgentConfig {
            provider_connections: None,
            default_provider: "auto".into(),
            ..Default::default()
        };
        let creds = CredentialSnapshot::with_values(
            BTreeMap::new(),
            BTreeMap::from([("OPENAI_API_KEY".into(), "sk-env".into())]),
        );
        let out = resolve_provider_connections(&cfg, &creds);
        assert!(out.connections.iter().any(|c| c.id == "openai"
            && c.kind == "openai"
            && c.base_url.is_none()
            && c.credential_base_url.is_none()));
    }

    #[test]
    fn missing_credentials_file_is_empty_and_load_never_writes() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = AgentConfig {
            provider_connections: None,
            ..Default::default()
        };
        let before = std::fs::read_dir(dir.path()).unwrap().count();
        let out = load_and_resolve_provider_connections(dir.path(), &cfg).unwrap();
        assert!(!out.connections.is_empty());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), before);
        assert!(!dir.path().join("credentials.json").exists());
    }

    #[test]
    fn migrated_credential_rebinds_after_credentials_are_repaired() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        std::fs::write(&path, "broken").unwrap();
        let cfg = AgentConfig {
            provider_connections: None,
            default_provider: "deepseek".into(),
            ..Default::default()
        };
        assert!(load_and_resolve_provider_connections(dir.path(), &cfg).is_err());
        std::fs::write(&path, r#"{"deepseek":"sk-restored"}"#).unwrap();
        let out = load_and_resolve_provider_connections(dir.path(), &cfg).unwrap();
        let conn = out.connections.iter().find(|c| c.id == "deepseek").unwrap();
        assert_eq!(
            conn.credential_base_url.as_deref(),
            Some("https://api.deepseek.com")
        );
        let creds = CredentialSnapshot::load(Some(&path)).unwrap();
        assert_eq!(
            resolve_connection_credential(conn, &creds).api_key,
            "sk-restored"
        );
    }
}
