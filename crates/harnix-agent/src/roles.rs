//! 预设角色定义、自定义 `.harnix/agents/*.md` 加载与 D26 四层模型绑定覆盖链。

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use harnix_workspace::config::ProviderConnectionConfig;
use serde::{Deserialize, Serialize};

use crate::connections::find_connection;
use crate::provider::DiscoveredModel;

/// 判断 `(provider, model)` 是否请求自动选型模式（Auto）。
pub fn is_auto_spec(provider: &str, model: &str) -> bool {
    let p = provider.trim().to_ascii_lowercase();
    let m = model.trim().to_ascii_lowercase();
    p == "auto" || m == "auto" || (p.is_empty() && m.is_empty())
}

/// 自动模式选型上下文。
#[derive(Debug, Clone, Default)]
pub struct AutoSelectionContext<'a> {
    pub role: &'a str,
    pub is_plan_mode: bool,
    pub has_images: bool,
    pub is_inline_edit: bool,
}

/// 自动模式选型结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoModelDecision {
    pub provider: String,
    pub model: String,
    pub reason: String,
    pub fallbacks: Vec<String>,
}

fn auto_model_score(m: &DiscoveredModel, ctx: &AutoSelectionContext<'_>) -> i32 {
    let id = m.id.to_ascii_lowercase();
    let mut score = if m.source == "live" { 20 } else { 5 };

    // 基础编程/通用能力权重
    if id.contains("claude-sonnet-4")
        || id.contains("claude-3-7-sonnet")
        || id.contains("claude-opus-4")
    {
        score += 45;
    } else if id.contains("deepseek-chat")
        || id.contains("deepseek-reasoner")
        || id.contains("gpt-4.1")
        || id.contains("o3")
        || id.contains("o4-mini")
        || id.contains("gpt-5")
    {
        score += 40;
    } else if id.contains("qwen-coder") || id.contains("coder") || id.contains("glm-4-plus") {
        score += 32;
    } else if id.contains("mini")
        || id.contains("haiku")
        || id.contains("air")
        || id.contains("lite")
    {
        score += 18;
    } else {
        score += 22;
    }

    if ctx.has_images {
        if m.supports_vision {
            score += 120;
        } else {
            score -= 80;
        }
    }

    let wants_reasoning =
        ctx.is_plan_mode || matches!(ctx.role, "designer" | "reviewer" | "diagnoser");
    if ctx.is_inline_edit {
        // 内联改写追求低延迟与稳定代码输出，避免纯慢速推理模型。
        if id.contains("reasoner")
            || id.contains("-r1")
            || id.starts_with("o1")
            || id == "o3"
            || id.starts_with("o3-")
        {
            score -= 50;
        }
        if id.contains("flash")
            || id.contains("mini")
            || id.contains("haiku")
            || id.contains("deepseek-chat")
            || id.contains("sonnet")
            || id.contains("gpt-4.1")
            || id.contains("coder")
        {
            score += 35;
        }
    } else if wants_reasoning {
        if m.supports_reasoning {
            score += 65;
        }
    } else if matches!(ctx.role, "implementer" | "fixer") {
        if id.contains("coder")
            || id.contains("sonnet")
            || id.contains("deepseek-chat")
            || id.contains("gpt-4.1")
        {
            score += 35;
        }
        if id.contains("reasoner") || id.contains("-r1") {
            score -= 5;
        }
    }

    score
}

/// 根据任务上下文从所有已配置供应商的可用模型目录中自动择优选型，并组装跨供应商备用链。
pub fn select_auto_model(
    catalog: &[DiscoveredModel],
    ctx: &AutoSelectionContext<'_>,
) -> Option<AutoModelDecision> {
    if catalog.is_empty() {
        return None;
    }
    let mut ranked: Vec<&DiscoveredModel> = catalog.iter().collect();
    ranked.sort_by(|a, b| {
        auto_model_score(b, ctx)
            .cmp(&auto_model_score(a, ctx))
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.id.cmp(&b.id))
    });
    let chosen = ranked[0];
    let reason = if ctx.has_images && chosen.supports_vision {
        "多模态图片".to_string()
    } else if ctx.is_inline_edit {
        "快速代码改写".to_string()
    } else if ctx.is_plan_mode || matches!(ctx.role, "designer" | "reviewer" | "diagnoser") {
        if chosen.supports_reasoning {
            "推理分析".to_string()
        } else {
            "规划审查".to_string()
        }
    } else {
        "代码实现".to_string()
    };

    let mut fallbacks = Vec::new();
    let mut used_providers = vec![chosen.provider.as_str()];
    for cand in ranked.iter().skip(1) {
        if fallbacks.len() >= 3 {
            break;
        }
        if !used_providers.contains(&cand.provider.as_str()) {
            used_providers.push(cand.provider.as_str());
            fallbacks.push(format!("{}::{}", cand.provider, cand.id));
        }
    }
    if fallbacks.is_empty() {
        for cand in ranked.iter().skip(1) {
            if fallbacks.len() >= 2 {
                break;
            }
            if cand.id != chosen.id || cand.provider != chosen.provider {
                fallbacks.push(format!("{}::{}", cand.provider, cand.id));
            }
        }
    }

    Some(AutoModelDecision {
        provider: chosen.provider.clone(),
        model: chosen.id.clone(),
        reason,
        fallbacks,
    })
}

/// 角色与模型绑定解析结果（D26 四层：全局 → 角色默认 → 项目级 → 单任务）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelBinding {
    pub provider: String,
    pub model: String,
    pub source_layer: String,
    pub fallbacks: Vec<String>,
    pub warnings: Vec<String>,
}

/// 单个 Agent 角色定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleProfile {
    pub name: String,
    pub title: String,
    pub description: String,
    pub system_prompt: String,
    pub default_model: Option<String>,
    #[serde(default)]
    pub fallbacks: Vec<String>,
    pub source: String,
}

/// 内置五个预设角色（FR-F12）。
pub fn preset_roles() -> Vec<RoleProfile> {
    vec![
        RoleProfile {
            name: "designer".to_string(),
            title: "架构设计 (designer)".to_string(),
            description: "分析需求与技术方案，给出清晰接口边界与实施计划。".to_string(),
            system_prompt: "你是 Harnix 的架构设计顾问（designer）。先阅读相关源码与规格文档，分析边界与风险，再给出清晰结论和可验证步骤。所有输出必须完全基于实际观测到的文件与命令输出。".to_string(),
            default_model: None,
            fallbacks: Vec::new(),
            source: "builtin".to_string(),
        },
        RoleProfile {
            name: "implementer".to_string(),
            title: "代码实现 (implementer)".to_string(),
            description: "在工作区中检索上下文、构造验证命令并生成待审代码补丁。".to_string(),
            system_prompt: "你是 Harnix 的实现工程师（implementer）。先读源码和相关测试，找到定义和调用方，做最小改动并验证。不要覆盖未提交的改动。".to_string(),
            default_model: None,
            fallbacks: Vec::new(),
            source: "builtin".to_string(),
        },
        RoleProfile {
            name: "diagnoser".to_string(),
            title: "故障诊断 (diagnoser)".to_string(),
            description: "根据错误日志与现象定位根因，列出可复现的验证证据。".to_string(),
            system_prompt: "你是 Harnix 的故障诊断专家（diagnoser）。用只读检查与沙箱复现命令定位真实根因，不要凭猜测下结论，并明确指出受影响文件、行号与复现证据。".to_string(),
            default_model: None,
            fallbacks: Vec::new(),
            source: "builtin".to_string(),
        },
        RoleProfile {
            name: "fixer".to_string(),
            title: "缺陷修复 (fixer)".to_string(),
            description: "围绕已定位的缺陷做最小范围修复与回归验证补丁。".to_string(),
            system_prompt: "你是 Harnix 的缺陷修复工程师（fixer）。做最小化且可逆的补丁提议，同步说明如何在沙箱中验证修复生效，不修改无关逻辑。".to_string(),
            default_model: None,
            fallbacks: Vec::new(),
            source: "builtin".to_string(),
        },
        RoleProfile {
            name: "reviewer".to_string(),
            title: "代码审查 (reviewer)".to_string(),
            description: "独立审校变更、安全性、边界条件与文档一致性。".to_string(),
            system_prompt: "你是 Harnix 的独立代码审查员（reviewer）。优先审查越界风险、权限安全、未处理错误与规格偏差，按严重程度列出问题与具体改进建议。".to_string(),
            default_model: None,
            fallbacks: Vec::new(),
            source: "builtin".to_string(),
        },
    ]
}

const MAX_PLUGIN_ROLES_BYTES: usize = 32 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginRoleDecl {
    name: String,
    title: String,
    description: String,
    system_prompt: String,
}

/// 从已核验的 `roles.json` 字节解析插件角色：仅接受设计稿规定的 4 个字段（`name`/`title`/`description`/`system_prompt`），补来源、空模型与空回退列表。
pub fn parse_plugin_roles_from_bytes(
    bytes: &[u8],
    source_label: &str,
) -> Result<Vec<RoleProfile>, String> {
    if bytes.len() > MAX_PLUGIN_ROLES_BYTES {
        return Err(format!(
            "插件角色文件超过 32 KiB 上限（实际 {} 字节）",
            bytes.len()
        ));
    }
    let decls: Vec<PluginRoleDecl> =
        serde_json::from_slice(bytes).map_err(|e| format!("解析插件 roles.json 失败: {e}"))?;
    let mut out = Vec::with_capacity(decls.len());
    for d in decls {
        let name = d.name.trim().to_ascii_lowercase();
        let (clean_prompt, _) = crate::instructions::sanitize_instruction_text(
            d.system_prompt.trim(),
            MAX_PLUGIN_ROLES_BYTES,
        );
        if name.is_empty() || name.contains(':') || clean_prompt.trim().is_empty() {
            return Err(format!("插件角色 `{}` 定义不合法或提示词为空", d.name));
        }
        out.push(RoleProfile {
            name,
            title: d.title.trim().to_string(),
            description: d.description.trim().to_string(),
            system_prompt: clean_prompt.trim().to_string(),
            default_model: None,
            fallbacks: Vec::new(),
            source: source_label.to_string(),
        });
    }
    Ok(out)
}

/// 加载预设角色并合并 `.harnix/agents/*.md` 自定义角色模板（FR-F12）。
pub fn load_roles(workspace_root: &Path) -> Vec<RoleProfile> {
    let mut map: BTreeMap<String, RoleProfile> = preset_roles()
        .into_iter()
        .map(|r| (r.name.clone(), r))
        .collect();

    let agents_dir = workspace_root.join(".harnix").join("agents");
    if agents_dir.is_dir()
        && let Ok(entries) = fs::read_dir(&agents_dir)
    {
        let mut paths: Vec<_> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "md") && p.is_file())
            .collect();
        paths.sort();

        for path in paths {
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let name = stem.trim().to_ascii_lowercase();
            if name.is_empty() {
                continue;
            }
            let (fm, body) = parse_role_markdown(&raw);
            let title = fm.title.unwrap_or_else(|| format!("{name} (custom)"));
            let description = fm
                .description
                .unwrap_or_else(|| "工作区自定义角色模板".to_string());
            let prompt = body.trim().to_string();
            if prompt.is_empty() {
                continue;
            }
            map.insert(
                name.clone(),
                RoleProfile {
                    name,
                    title,
                    description,
                    system_prompt: prompt,
                    default_model: fm.model,
                    fallbacks: fm.fallbacks,
                    source: path.display().to_string(),
                },
            );
        }
    }

    map.into_values().collect()
}

#[derive(Default)]
struct ParsedRoleFrontmatter {
    title: Option<String>,
    description: Option<String>,
    model: Option<String>,
    fallbacks: Vec<String>,
}

fn parse_role_markdown(raw: &str) -> (ParsedRoleFrontmatter, &str) {
    let trimmed = raw.trim_start_matches('\u{feff}');
    if let Some(after_start) = trimmed.strip_prefix("---\n")
        && let Some(end_idx) = after_start.find("\n---")
    {
        let fm = &after_start[..end_idx];
        let body = after_start[end_idx + 4..].trim_start_matches(['\r', '\n']);
        let mut parsed = ParsedRoleFrontmatter::default();
        for line in fm.lines() {
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
                if val.is_empty() {
                    continue;
                }
                match key.as_str() {
                    "title" => parsed.title = Some(val),
                    "description" => parsed.description = Some(val),
                    "model" | "default_model" => parsed.model = Some(val),
                    "fallbacks" => {
                        let inner = val.trim().trim_start_matches('[').trim_end_matches(']');
                        for item in inner.split(',') {
                            let cleaned = item
                                .trim()
                                .trim_matches('"')
                                .trim_matches('\'')
                                .trim()
                                .to_string();
                            if !cleaned.is_empty() {
                                parsed.fallbacks.push(cleaned);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        return (parsed, body);
    }
    (ParsedRoleFrontmatter::default(), trimmed)
}

/// 解析 `[provider::]model[@base_url]` 格式，未写 provider 时沿用 `default_provider`。
pub fn parse_provider_model_target(
    spec: &str,
    default_provider: &str,
) -> (String, String, Option<String>) {
    let trimmed = spec.trim();
    let (model_part, base_url) = match trimmed.rsplit_once('@') {
        Some((left, url)) if url.starts_with("http://") || url.starts_with("https://") => (
            left.trim(),
            Some(url.trim().trim_end_matches('/').to_string()),
        ),
        _ => (trimmed, None),
    };
    let mut provider = default_provider.trim().to_string();
    let mut model = String::new();
    apply_provider_model_spec(model_part, &mut provider, &mut model);
    (provider, model, base_url)
}

/// 解析 `[provider::]model` 格式（不含可选 `@base_url`）。
pub fn parse_provider_model_spec(spec: &str, default_provider: &str) -> (String, String) {
    let (provider, model, _) = parse_provider_model_target(spec, default_provider);
    (provider, model)
}

/// D26 三层模型绑定覆盖链：自动选型 → 角色默认 → 项目级配置 → 单任务临时指定。
#[allow(clippy::too_many_arguments)]
pub fn resolve_model_binding(
    role_name: &str,
    role_default_model: Option<&str>,
    role_config_map: &BTreeMap<String, String>,
    project_model_override: Option<&str>,
    task_provider_override: Option<&str>,
    task_model_override: Option<&str>,
    fallbacks: Vec<String>,
    implementer_model: Option<&str>,
    ignore_same_model_warning: bool,
) -> ModelBinding {
    let mut provider = "auto".to_string();
    let mut model = "auto".to_string();
    let mut source_layer = "auto".to_string();

    if let Some(m) = role_default_model.filter(|s| !s.trim().is_empty()) {
        apply_provider_model_spec(m, &mut provider, &mut model);
        source_layer = format!("role_template({role_name})");
    }
    if let Some(m) = role_config_map
        .get(role_name)
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        apply_provider_model_spec(m, &mut provider, &mut model);
        source_layer = format!("role_config({role_name})");
    }
    if let Some(m) = project_model_override.filter(|s| !s.trim().is_empty()) {
        apply_provider_model_spec(m, &mut provider, &mut model);
        source_layer = "project".to_string();
    }
    if let Some(p) = task_provider_override.filter(|s| !s.trim().is_empty()) {
        provider = p.to_string();
        source_layer = "task".to_string();
    }
    if let Some(m) = task_model_override.filter(|s| !s.trim().is_empty()) {
        apply_provider_model_spec(m, &mut provider, &mut model);
        source_layer = "task".to_string();
    }

    // 备用链去重并过滤掉与主绑定完全一致的项
    let mut dedup_fallbacks = Vec::new();
    let mut seen_targets = vec![(provider.clone(), model.clone())];
    for raw_fb in fallbacks {
        let trimmed = raw_fb.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (fb_p, fb_m, _) = parse_provider_model_target(trimmed, &provider);
        if fb_m.is_empty() || seen_targets.iter().any(|(p, m)| p == &fb_p && m == &fb_m) {
            continue;
        }
        seen_targets.push((fb_p, fb_m));
        dedup_fallbacks.push(trimmed.to_string());
    }

    let mut warnings = Vec::new();
    // FR-F26: reviewer 与 implementer 使用同模型时给出一次性温柔提示，允许保留并支持永久忽略。
    if !ignore_same_model_warning
        && role_name == "reviewer"
        && let Some(impl_model) = implementer_model
        && impl_model == format!("{provider}/{model}")
    {
        warnings.push(format!(
            "审查角色（reviewer）和实现角色（implementer）当前使用同一模型（{impl_model}），交叉审查容易存在盲区，建议为两个角色绑定不同模型。"
        ));
    }

    ModelBinding {
        provider,
        model,
        source_layer,
        fallbacks: dedup_fallbacks,
        warnings,
    }
}

/// 把旧绑定写法归一成 `<连接编号>::<模型>`；无法确认时返回空和提示，不能猜。
pub fn normalize_binding_spec(
    spec: &str,
    legacy_default_provider: &str,
    connections: &[ProviderConnectionConfig],
    catalog: &[DiscoveredModel],
) -> (Option<String>, Option<String>) {
    let trimmed = spec.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return (None, None);
    }
    if trimmed.contains("@http://") || trimmed.contains("@https://") {
        return (
            None,
            Some("旧绑定包含接口地址，已忽略，请重新选择模型".to_string()),
        );
    }
    if let Some((conn_id, model)) = trimmed.split_once("::") {
        let conn_id = conn_id.trim();
        let model = model.trim();
        if conn_id.is_empty() || model.is_empty() {
            return (None, Some("旧绑定格式不完整，请重新选择模型".to_string()));
        }
        if find_connection(connections, conn_id).is_some() {
            return (Some(format!("{conn_id}::{model}")), None);
        }
        return (
            None,
            Some(format!("旧绑定指向的连接 {conn_id} 不存在，请重新选择模型")),
        );
    }
    let legacy = legacy_default_provider.trim();
    if !legacy.is_empty()
        && !legacy.eq_ignore_ascii_case("auto")
        && let Some((conn, _)) = find_connection(connections, legacy)
    {
        return (Some(format!("{}::{trimmed}", conn.id)), None);
    }
    let mut providers: Vec<&str> = catalog
        .iter()
        .filter(|m| m.id == trimmed)
        .map(|m| m.provider.as_str())
        .collect();
    providers.sort_unstable();
    providers.dedup();
    match providers.as_slice() {
        [only] => (Some(format!("{only}::{trimmed}")), None),
        [] => (
            None,
            Some(format!(
                "旧绑定模型 {trimmed} 找不到所属连接，请重新选择模型"
            )),
        ),
        _ => (
            None,
            Some(format!(
                "旧绑定模型 {trimmed} 对应多条连接，无法确定，请重新选择模型"
            )),
        ),
    }
}

/// 校验角色职责所需能力与模型声明是否匹配（FR-F20：仅告警不阻断）。
pub fn check_role_model_capabilities(
    role_name: &str,
    caps: &crate::provider::ProviderCapabilities,
) -> Vec<String> {
    let mut warnings = Vec::new();
    if matches!(role_name, "implementer" | "fixer" | "diagnoser") && !caps.supports_tools {
        warnings.push(format!(
            "提示（FR-F20）：角色 `{role_name}` 需要工具调用能力，但当前绑定模型未声明 supports_tools，建议改用支持 Tool Calling 的模型。"
        ));
    }
    if matches!(role_name, "designer" | "reviewer") && caps.context_window < 32_768 {
        warnings.push(format!(
            "提示（FR-F20）：角色 `{role_name}` 建议搭配长上下文模型（>= 32k tokens），当前上下文窗口为 {}。",
            caps.context_window
        ));
    }
    warnings
}

fn apply_provider_model_spec(spec: &str, provider: &mut String, model: &mut String) {
    let trimmed = spec.trim();
    let model_part = match trimmed.rsplit_once('@') {
        Some((left, url)) if url.starts_with("http://") || url.starts_with("https://") => {
            left.trim()
        }
        _ => trimmed,
    };
    if let Some((p, m)) = model_part.split_once("::")
        && !p.trim().is_empty()
        && !m.trim().is_empty()
    {
        *provider = p.trim().to_string();
        *model = m.trim().to_string();
        return;
    }
    *model = model_part.to_string();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ProviderCapabilities;

    #[test]
    fn model_binding_four_layer_override_and_reviewer_warning() {
        let mut role_map = BTreeMap::new();
        role_map.insert("implementer".to_string(), "openai::gpt-5".to_string());
        role_map.insert(
            "reviewer".to_string(),
            "anthropic::claude-sonnet".to_string(),
        );

        let b1 = resolve_model_binding(
            "implementer",
            Some("ollama::qwen2.5-coder:14b"),
            &role_map,
            None,
            None,
            None,
            vec![
                "openai::gpt-5".to_string(),
                "ollama::qwen2.5-coder:7b".to_string(),
                "ollama::qwen2.5-coder:7b".to_string(),
            ],
            None,
            false,
        );
        assert_eq!(b1.provider, "openai");
        assert_eq!(b1.model, "gpt-5");
        assert_eq!(b1.source_layer, "role_config(implementer)");
        assert_eq!(b1.fallbacks, vec!["ollama::qwen2.5-coder:7b".to_string()]);

        let b2 = resolve_model_binding(
            "reviewer",
            None,
            &role_map,
            Some("openai::gpt-5"),
            None,
            None,
            Vec::new(),
            Some("openai/gpt-5"),
            false,
        );
        assert_eq!(b2.source_layer, "project");
        assert_eq!(b2.warnings.len(), 1);

        let b3 = resolve_model_binding(
            "reviewer",
            None,
            &role_map,
            Some("openai::gpt-5"),
            None,
            None,
            Vec::new(),
            Some("openai/gpt-5"),
            true,
        );
        assert!(b3.warnings.is_empty());
    }

    #[test]
    fn role_binding_starts_auto_and_priority_stays_role_then_project_then_task() {
        let mut map = BTreeMap::new();
        map.insert("reviewer".into(), "reviewer-conn::m-review".into());
        let b = resolve_model_binding(
            "reviewer",
            Some("template::m-tpl"),
            &map,
            Some("proj-conn::m-proj"),
            Some("task-conn"),
            Some("m-task"),
            vec![],
            None,
            true,
        );
        assert_eq!(
            (b.provider.as_str(), b.model.as_str()),
            ("task-conn", "m-task")
        );
        let b = resolve_model_binding(
            "reviewer",
            None,
            &BTreeMap::new(),
            None,
            None,
            None,
            vec![],
            None,
            true,
        );
        assert_eq!((b.provider.as_str(), b.model.as_str()), ("auto", "auto"));
        assert_eq!(b.source_layer, "auto");
    }

    #[test]
    fn legacy_binding_normalization_refuses_urls_and_unique_matches_plain_models() {
        use harnix_workspace::config::ProviderConnectionConfig;
        let con = |id: &str, kind: &str| ProviderConnectionConfig {
            id: id.into(),
            kind: kind.into(),
            display_name: id.into(),
            base_url: None,
            credential_base_url: None,
        };
        let model = |provider: &str, id: &str| DiscoveredModel {
            provider: provider.into(),
            provider_name: provider.into(),
            provider_kind: provider.into(),
            supports_reasoning_effort: false,
            id: id.into(),
            display_name: id.into(),
            supports_vision: false,
            supports_reasoning: false,
            context_window: 128_000,
            source: "preset".into(),
        };
        let conns = vec![con("conn-a", "openai"), con("conn-b", "deepseek")];
        let catalog = vec![model("conn-a", "gpt-4.1"), model("conn-b", "deepseek-chat")];
        let (norm, warn) = normalize_binding_spec(
            "openai::gpt-4.1@https://evil.example",
            "openai",
            &conns,
            &catalog,
        );
        assert!(norm.is_none());
        assert!(warn.unwrap().contains("接口地址"));
        assert_eq!(
            normalize_binding_spec("deepseek-chat", "deepseek", &conns, &catalog)
                .0
                .as_deref(),
            Some("conn-b::deepseek-chat")
        );
        assert!(
            normalize_binding_spec("auto", "deepseek", &conns, &catalog)
                .0
                .is_none()
        );
        assert!(
            normalize_binding_spec("missing::x", "deepseek", &conns, &catalog)
                .0
                .is_none()
        );
    }

    #[test]
    fn frontmatter_fallbacks_and_capability_warnings() {
        let raw = "---\ntitle: 审计员 (auditor)\ndescription: 安全审计\nmodel: anthropic::claude-sonnet-4-20250514\nfallbacks: [openai::gpt-4.1, deepseek::deepseek-chat]\nmax_steps: 24\n---\n只读审查安全边界。";
        let (fm, body) = parse_role_markdown(raw);
        assert_eq!(fm.title.as_deref(), Some("审计员 (auditor)"));
        assert_eq!(
            fm.model.as_deref(),
            Some("anthropic::claude-sonnet-4-20250514")
        );
        assert_eq!(
            fm.fallbacks,
            vec![
                "openai::gpt-4.1".to_string(),
                "deepseek::deepseek-chat".to_string()
            ]
        );
        assert_eq!(body, "只读审查安全边界。");

        // 旧模板里残留的 max_steps 不再解析，也不出现在序列化后的角色定义里
        let tmp = std::env::temp_dir().join(format!("harnix-role-fm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let agents_dir = tmp.join(".harnix").join("agents");
        fs::create_dir_all(&agents_dir).unwrap();
        fs::write(agents_dir.join("auditor.md"), raw).unwrap();
        let loaded = load_roles(&tmp);
        let auditor = loaded.iter().find(|r| r.name == "auditor").unwrap();
        let serialized = serde_json::to_string(auditor).unwrap();
        assert!(!serialized.contains("max_steps"), "{serialized}");
        let _ = fs::remove_dir_all(&tmp);

        let caps = ProviderCapabilities {
            supports_tools: false,
            context_window: 8192,
            ..ProviderCapabilities::default()
        };
        assert_eq!(check_role_model_capabilities("implementer", &caps).len(), 1);
        assert_eq!(check_role_model_capabilities("reviewer", &caps).len(), 1);
        assert!(
            check_role_model_capabilities("reviewer", &ProviderCapabilities::default()).is_empty()
        );
    }

    #[test]
    fn select_auto_model_routes_by_vision_reasoning_inline_edit_and_cross_provider_fallbacks() {
        let catalog = vec![
            DiscoveredModel {
                provider: "deepseek".to_string(),
                provider_name: "DeepSeek".to_string(),
                provider_kind: "deepseek".to_string(),
                supports_reasoning_effort: false,
                id: "deepseek-chat".to_string(),
                display_name: "deepseek-chat".to_string(),
                supports_vision: false,
                supports_reasoning: false,
                context_window: 128_000,
                source: "live".to_string(),
            },
            DiscoveredModel {
                provider: "deepseek".to_string(),
                provider_name: "DeepSeek".to_string(),
                provider_kind: "deepseek".to_string(),
                supports_reasoning_effort: false,
                id: "deepseek-reasoner".to_string(),
                display_name: "deepseek-reasoner".to_string(),
                supports_vision: false,
                supports_reasoning: true,
                context_window: 128_000,
                source: "live".to_string(),
            },
            DiscoveredModel {
                provider: "openai".to_string(),
                provider_name: "OpenAI".to_string(),
                provider_kind: "openai".to_string(),
                supports_reasoning_effort: true,
                id: "gpt-4.1".to_string(),
                display_name: "gpt-4.1".to_string(),
                supports_vision: true,
                supports_reasoning: false,
                context_window: 128_000,
                source: "live".to_string(),
            },
        ];

        assert!(is_auto_spec("auto", "auto"));
        assert!(is_auto_spec("deepseek", "auto"));
        assert!(!is_auto_spec("deepseek", "deepseek-chat"));

        // 带图片任务优先多模态模型
        let img = select_auto_model(
            &catalog,
            &AutoSelectionContext {
                role: "implementer",
                is_plan_mode: false,
                has_images: true,
                is_inline_edit: false,
            },
        )
        .unwrap();
        assert_eq!(img.provider, "openai");
        assert_eq!(img.model, "gpt-4.1");
        assert!(img.fallbacks.iter().any(|f| f.starts_with("deepseek::")));

        // 规划/审查任务优先推理模型
        let plan = select_auto_model(
            &catalog,
            &AutoSelectionContext {
                role: "reviewer",
                is_plan_mode: true,
                has_images: false,
                is_inline_edit: false,
            },
        )
        .unwrap();
        assert_eq!(plan.provider, "deepseek");
        assert_eq!(plan.model, "deepseek-reasoner");
        assert!(plan.fallbacks.iter().any(|f| f.starts_with("openai::")));

        // 内联改写优先低延迟代码模型，避免慢速 reasoner
        let ie = select_auto_model(
            &catalog,
            &AutoSelectionContext {
                role: "implementer",
                is_plan_mode: false,
                has_images: false,
                is_inline_edit: true,
            },
        )
        .unwrap();
        assert_ne!(ie.model, "deepseek-reasoner");
    }
}
