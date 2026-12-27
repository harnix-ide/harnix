//! `harnixd` 侧供应商连接读写：先校验、再按安全顺序落盘，不在加载时改凭据。

use std::path::{Path, PathBuf};

use harnix_agent::{
    CredentialSnapshot, connection_credential_status, effective_base_url, find_preset,
    normalize_base_url, preset_providers, resolve_provider_connections,
};
use harnix_protocol::{
    AgentProviderConfigReq, AgentProviderConfigResp, AgentProviderConnectionProto,
    AgentProviderPresetProto,
};
use harnix_workspace::config::{
    AgentConfig, ProviderConnectionConfig, load_resolved_config, load_user_config,
    save_user_agent_config,
};

use super::{AgentManager, AgentRuntimeConfig, DataEgressMode, DegradePolicy};

pub(super) struct LoadedAgentState {
    pub effective: AgentConfig,
    pub connections: Vec<ProviderConnectionConfig>,
    /// 供应商迁移提示。
    pub notices: Vec<String>,
    /// 普通配置诊断，和连接迁移提示分开展示。
    pub config_warnings: Vec<String>,
    /// 错误级配置诊断，会触发回退或越界，不能当成可关闭的普通提示。
    pub config_errors: Vec<String>,
    pub credentials: CredentialSnapshot,
    pub config_error: String,
    pub user_dir: Option<PathBuf>,
}

pub(super) fn map_agent_config(
    cfg: &AgentConfig,
    connections: &[ProviderConnectionConfig],
    credentials: &CredentialSnapshot,
) -> AgentRuntimeConfig {
    AgentRuntimeConfig {
        default_provider: cfg.default_provider.clone(),
        default_model: cfg.default_model.clone(),
        default_role: cfg.default_role.clone(),
        provider_connections: connections.to_vec(),
        credentials: credentials.clone(),
        base_url: cfg.base_url.clone(),
        provider_base_urls: cfg.provider_base_urls.clone(),
        egress_mode: DataEgressMode::parse_str(&cfg.egress_mode).unwrap_or_default(),
        role_bindings: cfg.role_bindings.clone(),
        role_fallbacks: cfg.role_fallbacks.clone(),
        project_model_override: cfg.project_model_override.clone(),
        extra_instruction_files: cfg.extra_instruction_files.clone(),
        max_grants_per_task: cfg.max_grants_per_task,
        ignore_same_model_review_warning: cfg.ignore_same_model_review_warning,
        require_verification_before_finish: cfg.require_verification_before_finish,
        enable_project_hooks: cfg.enable_project_hooks,
        reasoning_effort: harnix_agent::ReasoningEffort::parse_str(&cfg.reasoning_effort)
            .unwrap_or_default(),
        checkpoint_interval: cfg.checkpoint_interval,
        degrade_policy: DegradePolicy::FailClosed,
        web_search_provider: harnix_agent::WebSearchProvider::from_str_lossy(
            &cfg.web_search_provider,
        ),
        budget: harnix_agent::BudgetPolicy {
            max_budget_usd: if cfg.max_budget_cents > 0 {
                Some(f64::from(cfg.max_budget_cents) / 100.0)
            } else {
                None
            },
            ..Default::default()
        },
        ..Default::default()
    }
}

impl AgentManager {
    pub(super) fn load_agent_state(&self, ws_path: &Path) -> LoadedAgentState {
        let user_dir = self.runtime_dir.parent().map(Path::to_path_buf);
        let resolved = load_resolved_config(user_dir.as_deref(), ws_path);
        let effective = resolved.effective.agent.clone();
        let mut config_warnings = Vec::new();
        let mut config_errors = Vec::new();
        for diagnostic in resolved
            .diagnostics
            .iter()
            .filter(|d| d.path.starts_with("agent."))
        {
            let line = format!("{}: {}", diagnostic.path, diagnostic.message);
            if diagnostic.level == "error" {
                config_errors.push(line);
            } else {
                config_warnings.push(line);
            }
        }
        let mut notices = Vec::new();
        let cred_path = user_dir.as_ref().map(|d| d.join("credentials.json"));
        match CredentialSnapshot::load(cred_path.as_deref()) {
            Ok(credentials) => {
                let migration = resolve_provider_connections(&effective, &credentials);
                notices.extend(migration.notices);
                LoadedAgentState {
                    effective,
                    connections: migration.connections,
                    notices,
                    config_warnings,
                    config_errors,
                    credentials,
                    config_error: String::new(),
                    user_dir,
                }
            }
            Err(err) => {
                let connections = effective.provider_connections.clone().unwrap_or_default();
                LoadedAgentState {
                    effective,
                    connections,
                    notices,
                    config_warnings,
                    config_errors,
                    credentials: CredentialSnapshot::default(),
                    config_error: err,
                    user_dir,
                }
            }
        }
    }

    fn load_user_for_write(&self) -> Result<(PathBuf, AgentConfig), String> {
        let user_dir = self
            .runtime_dir
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| "无法定位用户配置目录".to_string())?;
        let cfg = load_user_config(&user_dir).effective.agent;
        Ok((user_dir, cfg))
    }

    fn load_user_with_credentials(
        &self,
    ) -> Result<(PathBuf, AgentConfig, CredentialSnapshot), String> {
        let (user_dir, cfg) = self.load_user_for_write()?;
        let creds = CredentialSnapshot::load(Some(&user_dir.join("credentials.json")))
            .map_err(|e| format!("凭据配置阻塞操作：{e}"))?;
        Ok((user_dir, cfg, creds))
    }

    pub(super) async fn apply_connection_save(
        &self,
        req: &AgentProviderConfigReq,
    ) -> Result<String, String> {
        let (user_dir, mut cfg, creds) = self.load_user_with_credentials()?;
        let mut list = match &cfg.provider_connections {
            Some(list) => list.clone(),
            None => resolve_provider_connections(&cfg, &creds).connections,
        };

        let requested_id = req.connection_id.trim().to_string();
        let existing_idx = if requested_id.is_empty() {
            None
        } else {
            Some(
                list.iter()
                    .position(|c| c.id == requested_id)
                    .ok_or_else(|| format!("供应商连接 {requested_id} 不存在"))?,
            )
        };

        let kind = match existing_idx {
            Some(idx) => {
                let old = &list[idx];
                let requested_kind = req.connection_kind.trim().to_ascii_lowercase();
                if !requested_kind.is_empty()
                    && !requested_kind.is_empty()
                    && requested_kind != old.kind
                {
                    return Err("供应商类型创建后不可修改，请删除后重新添加".to_string());
                }
                old.kind.clone()
            }
            None => {
                let k = req.connection_kind.trim().to_ascii_lowercase();
                if find_preset(&k).is_none() {
                    return Err("请选择有效的供应商类型".to_string());
                }
                k
            }
        };
        let preset = find_preset(&kind).ok_or_else(|| "请选择有效的供应商类型".to_string())?;
        let display_name = req.connection_display_name.trim().to_string();
        let name_len = display_name.chars().count();
        if display_name.is_empty() || name_len > 40 {
            return Err("连接名称需要 1 到 40 个字符".to_string());
        }
        if list.iter().any(|c| {
            Some(c.id.as_str()) != existing_idx.map(|i| list[i].id.as_str())
                && c.display_name.trim().eq_ignore_ascii_case(&display_name)
        }) {
            return Err(format!("连接名称“{display_name}”已存在"));
        }

        let raw_url = req.base_url.trim();
        let mut parsed_url = None;
        if raw_url.is_empty() {
            if kind == "custom" {
                return Err("自定义接口必须填写兼容接口地址".to_string());
            }
        } else {
            let url = url::Url::parse(raw_url).map_err(|_| "请检查模型服务地址".to_string())?;
            if !matches!(url.scheme(), "http" | "https")
                || !url.username().is_empty()
                || url.password().is_some()
                || url.host().is_none()
                || url.query().is_some()
                || url.fragment().is_some()
                || raw_url.contains(['\r', '\n', ' ', '\t', '"', '\\'])
            {
                return Err("请使用不含凭据、查询参数和空格的 HTTP 或 HTTPS 地址".to_string());
            }
            let normalized = normalize_base_url(raw_url);
            let default = normalize_base_url(preset.default_base_url);
            parsed_url = if normalized == default {
                None
            } else {
                Some(normalized)
            };
        }

        if !req.egress_mode.trim().is_empty() {
            let parsed = DataEgressMode::parse_str(&req.egress_mode)
                .ok_or_else(|| format!("未知数据出境模式: {}", req.egress_mode))?;
            cfg.egress_mode = parsed.as_str().to_string();
        }

        let new_key = req.api_key.trim();
        let has_new_key = !new_key.is_empty();
        if has_new_key && req.clear_api_key {
            return Err("不能同时清除旧密钥并填写新密钥".to_string());
        }
        let saved_keys_occupied: std::collections::BTreeSet<String> =
            creds.saved.keys().cloned().collect();
        let sequence = cfg.provider_connection_seq;

        if let Some(idx) = existing_idx {
            let old = list[idx].clone();
            let old_effective = effective_base_url(&old);
            let mut updated = ProviderConnectionConfig {
                id: old.id.clone(),
                kind: old.kind.clone(),
                display_name,
                base_url: parsed_url,
                credential_base_url: old.credential_base_url.clone(),
            };
            let new_effective = effective_base_url(&updated);
            let address_changed = old_effective != new_effective;
            let had_saved_key = old
                .credential_base_url
                .as_deref()
                .map(normalize_base_url)
                .is_some_and(|bound| bound == old_effective)
                && creds
                    .saved
                    .get(&old.id)
                    .is_some_and(|v| !v.trim().is_empty());
            if address_changed && had_saved_key && !has_new_key && !req.clear_api_key {
                return Err("地址已变更，请重新输入 API Key，或清除旧密钥后再保存".to_string());
            }
            if has_new_key || address_changed || req.clear_api_key {
                updated.credential_base_url = None;
            }
            list[idx] = updated.clone();
            cfg.provider_connections = Some(list.clone());
            save_user_agent_config(&user_dir, &cfg)
                .map_err(|e| format!("保存供应商连接配置失败: {e}"))?;
            if req.clear_api_key {
                let cpath = user_dir.join("credentials.json");
                let _ = harnix_agent::delete_provider_credential(&cpath, &updated.id);
            }
            if has_new_key {
                let cpath = user_dir.join("credentials.json");
                harnix_agent::save_provider_credential(&cpath, &updated.id, new_key)
                    .map_err(|e| format!("保存 API Key 失败: {e}"))?;
                if let Some(entry) = list.iter_mut().find(|c| c.id == updated.id) {
                    entry.credential_base_url = Some(new_effective);
                }
                cfg.provider_connections = Some(list);
                save_user_agent_config(&user_dir, &cfg)
                    .map_err(|e| format!("写回连接密钥绑定失败: {e}"))?;
            }
        } else {
            let mut seq = sequence;
            let new_id = loop {
                seq = seq.saturating_add(1);
                let candidate = format!("{kind}-{seq}");
                if !list.iter().any(|c| c.id == candidate)
                    && !saved_keys_occupied.contains(&candidate)
                {
                    break candidate;
                }
            };
            cfg.provider_connection_seq = seq;
            let mut conn = ProviderConnectionConfig {
                id: new_id,
                kind: kind.clone(),
                display_name,
                base_url: parsed_url,
                credential_base_url: None,
            };
            let effective = effective_base_url(&conn);
            list.push(conn.clone());
            cfg.provider_connections = Some(list.clone());
            save_user_agent_config(&user_dir, &cfg)
                .map_err(|e| format!("保存供应商连接配置失败: {e}"))?;
            if has_new_key {
                let cpath = user_dir.join("credentials.json");
                harnix_agent::save_provider_credential(&cpath, &conn.id, new_key)
                    .map_err(|e| format!("保存 API Key 失败: {e}"))?;
                conn.credential_base_url = Some(effective);
                if let Some(entry) = list.iter_mut().find(|c| c.id == conn.id) {
                    entry.credential_base_url = conn.credential_base_url.clone();
                }
                cfg.provider_connections = Some(list);
                save_user_agent_config(&user_dir, &cfg)
                    .map_err(|e| format!("写回连接密钥绑定失败: {e}"))?;
            }
        }
        Ok(format!(
            "已保存供应商连接“{}”",
            req.connection_display_name.trim()
        ))
    }

    pub(super) async fn apply_connection_clear_key(
        &self,
        req: &AgentProviderConfigReq,
    ) -> Result<String, String> {
        let (user_dir, mut cfg, creds) = self.load_user_with_credentials()?;
        let mut list = match &cfg.provider_connections {
            Some(list) => list.clone(),
            None => resolve_provider_connections(&cfg, &creds).connections,
        };
        let id = req.connection_id.trim();
        let idx = list
            .iter()
            .position(|c| c.id == id)
            .ok_or_else(|| format!("供应商连接 {id} 不存在"))?;
        list[idx].credential_base_url = None;
        cfg.provider_connections = Some(list);
        save_user_agent_config(&user_dir, &cfg).map_err(|e| format!("清除密钥绑定失败: {e}"))?;
        let cpath = user_dir.join("credentials.json");
        match harnix_agent::delete_provider_credential(&cpath, id) {
            Ok(_) => Ok("已清除该连接的 API Key".to_string()),
            Err(err) => Ok(format!(
                "已清除连接密钥绑定，但清理凭据文件失败：{err}；该密钥不再被使用"
            )),
        }
    }

    pub(super) async fn apply_connection_delete(
        &self,
        req: &AgentProviderConfigReq,
    ) -> Result<String, String> {
        let (user_dir, mut cfg) = self.load_user_for_write()?;
        let mut list = match &cfg.provider_connections {
            Some(list) => list.clone(),
            None => {
                let creds = CredentialSnapshot::load(Some(&user_dir.join("credentials.json")))
                    .map_err(|err| {
                        format!("凭据文件不可读，无法确认迁移后的供应商连接列表：{err}")
                    })?;
                resolve_provider_connections(&cfg, &creds).connections
            }
        };
        let id = req.connection_id.trim();
        let idx = list
            .iter()
            .position(|c| c.id == id)
            .ok_or_else(|| format!("供应商连接 {id} 不存在"))?;
        let removed = list.remove(idx);
        cfg.provider_connections = Some(list);
        save_user_agent_config(&user_dir, &cfg).map_err(|e| format!("删除供应商连接失败: {e}"))?;
        let cpath = user_dir.join("credentials.json");
        let warning = harnix_agent::delete_provider_credential(&cpath, id)
            .err()
            .map(|e| format!("；清理凭据文件失败：{e}（密钥已不再使用）"))
            .unwrap_or_default();
        Ok(format!(
            "已删除供应商连接“{}”{warning}",
            removed.display_name
        ))
    }
    pub(super) async fn apply_role_save(
        &self,
        req: &AgentProviderConfigReq,
    ) -> Result<String, String> {
        let (user_dir, mut cfg, creds) = self.load_user_with_credentials()?;
        let connections = match &cfg.provider_connections {
            Some(list) => list.clone(),
            None => resolve_provider_connections(&cfg, &creds).connections,
        };
        let catalog: Vec<harnix_agent::DiscoveredModel> = self
            .resolve_provider_catalog(&creds, &cfg, &connections, false, false)
            .await
            .into_iter()
            .flat_map(|r| r.models)
            .collect();
        let mut binding_notes = Vec::new();
        for upd in &req.role_updates {
            let role_key = upd.role.trim().to_ascii_lowercase();
            if role_key.is_empty() {
                continue;
            }
            let raw_binding = upd.binding.trim();
            if raw_binding.is_empty() || raw_binding.eq_ignore_ascii_case("auto") {
                cfg.role_bindings.remove(&role_key);
            } else {
                let (normalized, warning) = harnix_agent::roles::normalize_binding_spec(
                    raw_binding,
                    &cfg.default_provider,
                    &connections,
                    &catalog,
                );
                match (normalized, warning) {
                    (Some(norm), _) => {
                        cfg.role_bindings.insert(role_key.clone(), norm);
                    }
                    (None, Some(warn)) => {
                        cfg.role_bindings.remove(&role_key);
                        binding_notes
                            .push(format!("角色 {role_key} 的旧绑定已按未绑定清除：{warn}"));
                    }
                    (None, None) => {
                        cfg.role_bindings.remove(&role_key);
                    }
                }
            }
            let mut fbs = Vec::new();
            for raw in &upd.fallbacks {
                if raw.trim().is_empty() {
                    continue;
                }
                if let (Some(norm), _) = harnix_agent::roles::normalize_binding_spec(
                    raw.trim(),
                    &cfg.default_provider,
                    &connections,
                    &catalog,
                ) && !fbs.contains(&norm)
                {
                    fbs.push(norm);
                }
            }
            if fbs.is_empty() {
                cfg.role_fallbacks.remove(&role_key);
            } else {
                cfg.role_fallbacks.insert(role_key, fbs);
            }
        }
        cfg.ignore_same_model_review_warning = req.ignore_same_model_review_warning;
        cfg.require_verification_before_finish = req.require_verification_before_finish;
        cfg.enable_project_hooks = req.enable_project_hooks;
        cfg.max_budget_cents = req.max_budget_cents;
        if !req.web_search_provider.trim().is_empty() {
            cfg.web_search_provider =
                harnix_agent::WebSearchProvider::from_str_lossy(&req.web_search_provider)
                    .as_str()
                    .to_string();
        }
        if !req.egress_mode.trim().is_empty() {
            let parsed = DataEgressMode::parse_str(&req.egress_mode)
                .ok_or_else(|| format!("未知数据出境模式: {}", req.egress_mode))?;
            cfg.egress_mode = parsed.as_str().to_string();
        }
        cfg.provider_connections = Some(connections);
        save_user_agent_config(&user_dir, &cfg)
            .map_err(|e| format!("保存角色模型路由配置失败: {e}"))?;
        if binding_notes.is_empty() {
            Ok("已保存角色模型路由配置".to_string())
        } else {
            Ok(format!(
                "已保存角色模型路由配置；{}",
                binding_notes.join("；")
            ))
        }
    }
}

pub(super) fn build_connection_protos(
    connections: &[ProviderConnectionConfig],
    creds: &CredentialSnapshot,
    catalog_results: &[harnix_agent::ProviderModelsResult],
    has_config_error: bool,
) -> Vec<AgentProviderConnectionProto> {
    let by_id: std::collections::HashMap<&str, &harnix_agent::ProviderModelsResult> =
        catalog_results
            .iter()
            .map(|r| (r.provider.as_str(), r))
            .collect();
    connections
        .iter()
        .map(|conn| {
            let preset = find_preset(&conn.kind).unwrap_or_else(|| {
                harnix_agent::preset_providers()
                    .into_iter()
                    .find(|p| p.id == "custom")
                    .expect("custom preset")
            });
            let (has_cred, source) = if has_config_error {
                (false, "none".to_string())
            } else {
                connection_credential_status(conn, creds)
            };
            let res = by_id.get(conn.id.as_str()).copied();
            AgentProviderConnectionProto {
                id: conn.id.clone(),
                kind: conn.kind.clone(),
                display_name: conn.display_name.clone(),
                base_url: effective_base_url(conn),
                default_base_url: normalize_base_url(preset.default_base_url),
                api_key_env: preset.api_key_env.to_string(),
                is_local: preset.is_local,
                has_credential: has_cred,
                credential_source: source,
                fetched_models: res
                    .map(|r| r.models.iter().map(|m| m.id.clone()).collect())
                    .unwrap_or_default(),
                models_fetched_live: res.is_some_and(|r| r.fetched_live),
                fetch_error: res.and_then(|r| r.error.clone()).unwrap_or_default(),
            }
        })
        .collect()
}

pub(super) fn build_preset_protos() -> Vec<AgentProviderPresetProto> {
    preset_providers()
        .iter()
        .map(|p| AgentProviderPresetProto {
            id: p.id.to_string(),
            display_name: p.display_name.to_string(),
            default_base_url: default_base_url_of(p.id),
            default_model: p.default_model.to_string(),
            suggested_models: p
                .suggested_models
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            api_key_env: p.api_key_env.to_string(),
            is_local: p.is_local,
            has_credential: false,
            credential_source: "none".to_string(),
            configured_base_url: String::new(),
            fetched_models: Vec::new(),
            models_fetched_live: false,
            fetch_error: String::new(),
        })
        .collect()
}

fn default_base_url_of(kind: &str) -> String {
    find_preset(kind)
        .map(|p| normalize_base_url(p.default_base_url))
        .unwrap_or_default()
}

pub(super) fn make_blocked_config_response(
    state: &LoadedAgentState,
    catalog_results: &[harnix_agent::ProviderModelsResult],
) -> AgentProviderConfigResp {
    let protos = build_connection_protos(
        &state.connections,
        &state.credentials,
        catalog_results,
        true,
    );
    AgentProviderConfigResp {
        ok: false,
        default_provider: state.effective.default_provider.clone(),
        default_model: state.effective.default_model.clone(),
        base_url: state.effective.base_url.clone().unwrap_or_default(),
        egress_mode: state.effective.egress_mode.clone(),
        presets: build_preset_protos(),
        message: state.config_error.clone(),
        roles: Vec::new(),
        ignore_same_model_review_warning: state.effective.ignore_same_model_review_warning,
        require_verification_before_finish: state.effective.require_verification_before_finish,
        enable_project_hooks: state.effective.enable_project_hooks,
        reasoning_effort: state.effective.reasoning_effort.clone(),
        available_models: Vec::new(),
        auto_resolved_label: String::new(),
        connections: protos,
        config_notices: state.notices.clone(),
        config_error: state.config_error.clone(),
        config_warnings: state.config_warnings.clone(),
        config_errors: state.config_errors.clone(),
        max_budget_cents: state.effective.max_budget_cents,
        web_search_provider: state.effective.web_search_provider.clone(),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use harnix_agent::resolve_connection_credential;
    use harnix_protocol::AgentProviderConfigReq;
    use std::sync::Arc;

    fn tempdir() -> std::path::PathBuf {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "harnix-conn-test-{}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn manager(root: &Path) -> AgentManager {
        let runtime = root.join("runtime");
        AgentManager::new(runtime, Arc::new(crate::lsp::LspManager::disk_only()))
    }

    fn empty_user_cfg(user_dir: &Path, runtime_dir: &Path) {
        std::fs::create_dir_all(user_dir).unwrap();
        std::fs::create_dir_all(runtime_dir).unwrap();
        let cfg = AgentConfig {
            provider_connections: Some(Vec::new()),
            ..Default::default()
        };
        save_user_agent_config(user_dir, &cfg).unwrap();
    }

    fn save_req(id: &str, kind: &str, name: &str, url: &str, key: &str) -> AgentProviderConfigReq {
        AgentProviderConfigReq {
            connection_save: true,
            connection_id: id.into(),
            connection_kind: kind.into(),
            connection_display_name: name.into(),
            base_url: url.into(),
            api_key: key.into(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn saves_same_kind_twice_with_distinct_keys_and_validates_names_and_kind() {
        let tmp = tempdir();
        let user = tmp.as_path();
        let runtime = tmp.join("rt");
        empty_user_cfg(user, &runtime);
        let mgr = manager(&tmp);
        let url1 = "https://one.example/v1";
        let url2 = "https://two.example/v1";

        let msg = mgr
            .apply_connection_save(&save_req("", "custom", "A", url1, "sk-a"))
            .await
            .unwrap();
        assert!(msg.contains('A'));
        let msg = mgr
            .apply_connection_save(&save_req("", "custom", "B", url2, "sk-b"))
            .await
            .unwrap();
        assert!(msg.contains('B'));
        let saved = harnix_workspace::config::load_user_config(user)
            .effective
            .agent;
        let list = saved.provider_connections.unwrap();
        assert_eq!(list.len(), 2);
        assert_ne!(list[0].id, list[1].id);
        assert_eq!(saved.provider_connection_seq, 2);
        let creds = CredentialSnapshot::load(Some(&user.join("credentials.json"))).unwrap();
        assert_eq!(
            creds.saved.get(&list[0].id).map(String::as_str),
            Some("sk-a")
        );
        assert_eq!(
            creds.saved.get(&list[1].id).map(String::as_str),
            Some("sk-b")
        );

        let e = mgr
            .apply_connection_save(&save_req("", "custom", "a", url2, "sk"))
            .await
            .unwrap_err();
        assert!(e.contains("已存在"));
        let e = mgr
            .apply_connection_save(&save_req("", "openai", "", "", ""))
            .await
            .unwrap_err();
        assert!(e.contains("1 到 40"));
        let e = mgr
            .apply_connection_save(&save_req("", "custom", "C", "", ""))
            .await
            .unwrap_err();
        assert!(e.contains("必须填写"));
        let e = mgr
            .apply_connection_save(&save_req(&list[0].id, "openai", "A2", url1, ""))
            .await
            .unwrap_err();
        assert!(e.contains("不可修改"));
    }

    #[tokio::test]
    async fn changed_address_rejects_empty_key_and_clears_binding_on_new_key() {
        let tmp = tempdir();
        let user = tmp.as_path();
        let runtime = tmp.join("rt");
        empty_user_cfg(user, &runtime);
        let mgr = manager(&tmp);
        mgr.apply_connection_save(&save_req(
            "",
            "custom",
            "A",
            "https://one.example/v1",
            "sk-a",
        ))
        .await
        .unwrap();
        let list = harnix_workspace::config::load_user_config(user)
            .effective
            .agent
            .provider_connections
            .unwrap();
        let id = &list[0].id;
        let mut req = save_req(id, "custom", "A", "https://two.example/v1", "");
        let err = mgr.apply_connection_save(&req).await.unwrap_err();
        assert!(err.contains("地址已变更"));
        let saved = harnix_workspace::config::load_user_config(user)
            .effective
            .agent;
        assert_eq!(
            saved.provider_connections.unwrap()[0].base_url.as_deref(),
            Some("https://one.example/v1")
        );

        // 仅末尾斜杠和域名大小写不算改地址，空密钥允许保存并保留密钥。
        req.base_url = "https://ONE.example/v1/".into();
        req.api_key = String::new();
        mgr.apply_connection_save(&req).await.unwrap();
        let saved = harnix_workspace::config::load_user_config(user)
            .effective
            .agent;
        let conn = &saved.provider_connections.unwrap()[0];
        assert_eq!(conn.base_url.as_deref(), Some("https://one.example/v1"));
        assert_eq!(
            conn.credential_base_url.as_deref(),
            Some("https://one.example/v1")
        );
        let creds = CredentialSnapshot::load(Some(&user.join("credentials.json"))).unwrap();
        assert_eq!(resolve_connection_credential(conn, &creds).api_key, "sk-a");

        req.base_url = "https://two.example/v1".into();
        req.api_key = "sk-new".into();
        mgr.apply_connection_save(&req).await.unwrap();
        let saved = harnix_workspace::config::load_user_config(user)
            .effective
            .agent;
        let conn = &saved.provider_connections.unwrap()[0];
        assert_eq!(conn.base_url.as_deref(), Some("https://two.example/v1"));
        assert_eq!(
            conn.credential_base_url.as_deref(),
            Some("https://two.example/v1")
        );
        let creds = CredentialSnapshot::load(Some(&user.join("credentials.json"))).unwrap();
        assert_eq!(
            resolve_connection_credential(conn, &creds).api_key,
            "sk-new"
        );
    }

    #[tokio::test]
    async fn clear_and_delete_remove_credentials_and_corrupt_creds_blocks_save_but_not_delete() {
        let tmp = tempdir();
        let user = tmp.as_path();
        let runtime = tmp.join("rt");
        empty_user_cfg(user, &runtime);
        let mgr = manager(&tmp);
        mgr.apply_connection_save(&save_req(
            "",
            "custom",
            "A",
            "https://one.example/v1",
            "sk-a",
        ))
        .await
        .unwrap();
        let id = harnix_workspace::config::load_user_config(user)
            .effective
            .agent
            .provider_connections
            .unwrap()[0]
            .id
            .clone();
        let req = AgentProviderConfigReq {
            connection_id: id.clone(),
            clear_api_key: true,
            ..Default::default()
        };
        mgr.apply_connection_clear_key(&req).await.unwrap();
        let saved = harnix_workspace::config::load_user_config(user)
            .effective
            .agent;
        assert!(
            saved.provider_connections.unwrap()[0]
                .credential_base_url
                .is_none()
        );
        let creds = CredentialSnapshot::load(Some(&user.join("credentials.json"))).unwrap();
        assert!(!creds.saved.contains_key(&id));

        std::fs::write(user.join("credentials.json"), "{broken").unwrap();
        let mut save = save_req(&id, "custom", "A", "https://one.example/v1", "sk");
        save.connection_id = id.clone();
        let err = mgr.apply_connection_save(&save).await.unwrap_err();
        assert!(err.contains("凭据配置阻塞"));
        let mut del = AgentProviderConfigReq {
            connection_delete: true,
            connection_id: id.clone(),
            ..Default::default()
        };
        del.connection_delete = true;
        mgr.apply_connection_delete(&del).await.unwrap();
        let saved = harnix_workspace::config::load_user_config(user)
            .effective
            .agent;
        assert!(saved.provider_connections.unwrap().is_empty());
    }

    #[tokio::test]
    async fn deleting_migrated_legacy_connection_works_before_any_save() {
        let tmp = tempdir();
        let user = tmp.as_path();
        let runtime = tmp.join("rt");
        std::fs::create_dir_all(user).unwrap();
        std::fs::create_dir_all(&runtime).unwrap();
        let cfg = AgentConfig {
            provider_connections: None,
            default_provider: "openai".into(),
            ..Default::default()
        };
        save_user_agent_config(user, &cfg).unwrap();
        std::fs::write(user.join("credentials.json"), r#"{"openai":"sk-old"}"#).unwrap();
        let mgr = manager(&tmp);
        let state = mgr.load_agent_state(&tmp);
        assert!(
            state.connections.iter().any(|c| c.id == "openai"),
            "旧配置应展示迁移后的连接"
        );
        let req = AgentProviderConfigReq {
            connection_delete: true,
            connection_id: "openai".into(),
            ..Default::default()
        };
        mgr.apply_connection_delete(&req).await.unwrap();
        let saved = load_user_config(user).effective.agent;
        assert!(saved.provider_connections.unwrap().is_empty());
        let creds = CredentialSnapshot::load(Some(&user.join("credentials.json"))).unwrap();
        assert!(!creds.saved.contains_key("openai"));
    }

    #[tokio::test]
    async fn saving_roles_clears_stale_binding_and_keeps_other_settings() {
        let tmp = tempdir();
        let user = tmp.as_path();
        let runtime = tmp.join("rt");
        empty_user_cfg(user, &runtime);
        let mut cfg = load_user_config(user).effective.agent;
        cfg.role_bindings
            .insert("reviewer".into(), "gone::model".into());
        save_user_agent_config(user, &cfg).unwrap();
        let mgr = manager(&tmp);
        let req = AgentProviderConfigReq {
            save: true,
            role_updates: vec![harnix_protocol::AgentRoleBindingUpdateProto {
                role: "reviewer".into(),
                binding: "gone::model".into(),
                fallbacks: Vec::new(),
            }],
            ignore_same_model_review_warning: true,
            ..Default::default()
        };
        let msg = mgr.apply_role_save(&req).await.unwrap();
        assert!(msg.contains("按未绑定清除"), "{msg}");
        let saved = load_user_config(user).effective.agent;
        assert!(!saved.role_bindings.contains_key("reviewer"));
        assert!(saved.ignore_same_model_review_warning);
    }

    fn discovered_model(provider: &str, id: &str) -> harnix_agent::DiscoveredModel {
        harnix_agent::DiscoveredModel {
            provider: provider.into(),
            provider_name: "OpenAI".into(),
            id: id.into(),
            display_name: id.into(),
            provider_kind: "openai".into(),
            supports_reasoning_effort: false,
            supports_vision: false,
            supports_reasoning: false,
            context_window: 128_000,
            source: "live".into(),
        }
    }

    async fn seed_live_catalog(
        mgr: &AgentManager,
        cfg: &AgentConfig,
        creds: &CredentialSnapshot,
        fetched_at: std::time::Instant,
    ) {
        let connections = cfg.provider_connections.clone().unwrap_or_default();
        let conn_id = connections
            .first()
            .map(|c| c.id.clone())
            .unwrap_or_default();
        let fingerprint = super::super::provider_catalog_fingerprint(cfg, &connections, creds);
        *mgr.model_catalog_cache.lock().await = Some(super::super::CachedModelCatalog {
            fingerprint,
            fetched_at,
            results: vec![harnix_agent::ProviderModelsResult {
                provider: conn_id.clone(),
                provider_name: "OpenAI".into(),
                base_url: "https://proxy.example/v1".into(),
                models: vec![discovered_model(&conn_id, "my-live-model")],
                fetched_live: true,
                error: None,
            }],
        });
    }

    #[tokio::test]
    async fn role_save_normalizes_legacy_bare_binding_with_cached_live_models() {
        let tmp = tempdir();
        let user = tmp.as_path();
        let runtime = tmp.join("rt");
        empty_user_cfg(user, &runtime);
        let mgr = manager(&tmp);
        mgr.apply_connection_save(&save_req(
            "",
            "openai",
            "OpenAI",
            "https://proxy.example/v1",
            "sk",
        ))
        .await
        .unwrap();
        let mut cfg = load_user_config(user).effective.agent;
        cfg.role_bindings
            .insert("reviewer".into(), "my-live-model".into());
        save_user_agent_config(user, &cfg).unwrap();
        let creds = CredentialSnapshot::load(Some(&user.join("credentials.json"))).unwrap();
        seed_live_catalog(&mgr, &cfg, &creds, std::time::Instant::now()).await;
        let req = AgentProviderConfigReq {
            save_roles: true,
            role_updates: vec![harnix_protocol::AgentRoleBindingUpdateProto {
                role: "reviewer".into(),
                binding: "my-live-model".into(),
                fallbacks: vec!["my-live-model".into()],
            }],
            ..Default::default()
        };
        mgr.apply_role_save(&req).await.unwrap();
        let saved = load_user_config(user).effective.agent;
        assert_eq!(
            saved.role_bindings.get("reviewer").map(String::as_str),
            Some("openai-1::my-live-model")
        );
        assert_eq!(
            saved.role_fallbacks.get("reviewer").map(Vec::as_slice),
            Some(["openai-1::my-live-model".to_string()].as_slice())
        );
    }

    #[tokio::test]
    async fn provider_config_save_roles_keeps_stale_live_catalog() {
        let tmp = tempdir();
        let user = tmp.as_path();
        let runtime = tmp.join("rt");
        empty_user_cfg(user, &runtime);
        let mgr = manager(&tmp);
        mgr.apply_connection_save(&save_req(
            "",
            "openai",
            "OpenAI",
            "https://proxy.example/v1",
            "sk",
        ))
        .await
        .unwrap();
        let cfg = load_user_config(user).effective.agent;
        let creds = CredentialSnapshot::load(Some(&user.join("credentials.json"))).unwrap();
        let stale = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(3600))
            .unwrap();
        seed_live_catalog(&mgr, &cfg, &creds, stale).await;
        let ws = tmp.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let req = AgentProviderConfigReq {
            workspace_root: ws.to_string_lossy().into(),
            save_roles: true,
            egress_mode: cfg.egress_mode.clone(),
            ..Default::default()
        };
        let resp = mgr.handle_provider_config(&req).await.unwrap();
        assert!(resp.ok, "{}", resp.message);
        assert!(
            resp.available_models
                .iter()
                .any(|m| m.provider == "openai-1" && m.id == "my-live-model"),
            "保存角色不应把已缓存的实时模型目录降级为兜底目录: {:?}",
            resp.available_models
                .iter()
                .map(|m| format!("{}/{}", m.provider, m.id))
                .collect::<Vec<_>>()
        );
        assert!(mgr.model_catalog_cache.lock().await.is_some());
    }

    #[tokio::test]
    async fn empty_connection_list_round_trips_after_deleting_last_connection() {
        let tmp = tempdir();
        let user = tmp.as_path();
        let runtime = tmp.join("rt");
        empty_user_cfg(user, &runtime);
        let mgr = manager(&tmp);
        mgr.apply_connection_save(&save_req("", "openai", "A", "", "sk-a"))
            .await
            .unwrap();
        let id = harnix_workspace::config::load_user_config(user)
            .effective
            .agent
            .provider_connections
            .unwrap()[0]
            .id
            .clone();
        let del = AgentProviderConfigReq {
            connection_delete: true,
            connection_id: id,
            ..Default::default()
        };
        mgr.apply_connection_delete(&del).await.unwrap();
        let text = std::fs::read_to_string(user.join("config.toml")).unwrap();
        assert!(text.contains("provider_connections = []"), "{text}");
        let state = mgr.load_agent_state(&tmp);
        assert!(state.connections.is_empty());
        assert!(state.config_error.is_empty());
    }

    #[test]
    fn config_errors_are_split_from_warnings() {
        let tmp = tempdir();
        let runtime = tmp.join("rt");
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::write(
            tmp.join("config.toml"),
            "[agent]\negress_mode = \"invalid\"\nmax_grants_per_task = 0\nunknown_agent_key = 1\n",
        )
        .unwrap();
        let mgr = manager(&tmp);
        let state = mgr.load_agent_state(&tmp);
        assert!(
            state
                .config_errors
                .iter()
                .any(|line| line.contains("agent.egress_mode")),
            "{:?}",
            state.config_errors
        );
        assert!(
            state
                .config_errors
                .iter()
                .any(|line| line.contains("agent.max_grants_per_task")),
            "{:?}",
            state.config_errors
        );
        assert!(
            state
                .config_warnings
                .iter()
                .all(|line| !line.contains("egress_mode") && !line.contains("max_grants_per_task")),
            "{:?}",
            state.config_warnings
        );
        assert!(
            state
                .config_warnings
                .iter()
                .any(|line| line.contains("unknown_agent_key")),
            "{:?}",
            state.config_warnings
        );
    }
}
