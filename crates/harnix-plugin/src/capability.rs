//! 插件能力授权纯判断：按用户、工作区、来源、摘要、实例代次与作用域做交集裁决。

use serde::{Deserialize, Serialize};

use crate::lifecycle::InstanceRef;
use crate::manifest::CapabilityDecl;
use crate::resolve::PackageRef;

/// 单条能力授权的效果（明确拒绝优先于允许）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GrantEffect {
    Allow,
    Deny,
}

/// 绑定到用户、规范工作区、来源、插件 ID、内容摘要与作用域的持久化授权记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityGrant {
    pub user_id: String,
    pub workspace: String,
    pub source: String,
    pub plugin_id: String,
    pub content_sha256: String,
    pub resource: String,
    pub action: String,
    pub scope: Vec<String>,
    pub effect: GrantEffect,
    pub revoked: bool,
}

/// Agent 当前上下文附加的权限收紧约束（调用链只能收紧，不能放宽）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentLimits {
    pub read_only_only: bool,
    pub denied_capabilities: Vec<String>,
}

/// 待裁决的一次宿主动作请求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Action {
    pub resource: String,
    pub action: String,
    pub target: String,
    pub requires_write_control: bool,
    /// 标识仅用于已确认的纯文本展示/模板读取，绝不能借此推导任何执行权限。
    pub is_text_declaration_only: bool,
}

/// 服务端构造的完整鉴权上下文（所有身份字段均由服务端来源确定）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallContext {
    pub user_id: String,
    pub workspace: String,
    pub package: PackageRef,
    pub target_instance: InstanceRef,
    pub active_instance: Option<InstanceRef>,
    pub has_workspace_access: bool,
    pub has_write_control: bool,
    pub manifest_capabilities: Vec<CapabilityDecl>,
    pub grants: Vec<CapabilityGrant>,
    pub host_policy_denies: Vec<String>,
    pub caller_allows: bool,
    pub agent_limits: AgentLimits,
    pub interactive: bool,
}

/// 能力裁决结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

/// 纯函数鉴权入口。
pub fn decide(ctx: &CallContext, action: &Action) -> Decision {
    decide_with_reason(ctx, action).0
}

/// 带稳定拒绝/询问原因的内部裁决函数（供 `MockPluginHost` 与审计日志记录原因）。
pub fn decide_with_reason(ctx: &CallContext, action: &Action) -> (Decision, &'static str) {
    if !ctx.has_workspace_access || !ctx.caller_allows {
        return (Decision::Deny, "CALLER_FORBIDDEN");
    }
    if action.requires_write_control && !ctx.has_write_control {
        return (Decision::Deny, "WORKSPACE_READ_ONLY");
    }
    let Some(active) = &ctx.active_instance else {
        return (Decision::Deny, "INSTANCE_NOT_ACTIVE");
    };
    if active != &ctx.target_instance
        || active.workspace != ctx.workspace
        || active.plugin_id != ctx.package.id
    {
        return (Decision::Deny, "PLUGIN_STALE");
    }

    let cap_key = format!("{}.{}", action.resource, action.action);
    if ctx
        .host_policy_denies
        .iter()
        .any(|d| d == "*" || d == &cap_key)
    {
        return (Decision::Deny, "HOST_POLICY_DENIED");
    }
    if ctx
        .agent_limits
        .denied_capabilities
        .iter()
        .any(|d| d == "*" || d == &cap_key)
    {
        return (Decision::Deny, "AGENT_LIMIT_DENIED");
    }
    if ctx.agent_limits.read_only_only && is_mutating_action(&action.resource, &action.action) {
        return (Decision::Deny, "AGENT_READ_ONLY");
    }

    // 纯文本声明仅允许用于受控文本读取，绝不能由空能力列表推导出任何文件/命令/外网执行权
    if action.is_text_declaration_only {
        if action.resource == "declaration" && action.action == "read" {
            return (Decision::Allow, "DECLARATION_READ_ALLOWED");
        }
        return (Decision::Deny, "DECLARATION_CANNOT_EXECUTE");
    }

    // 工作区前缀只在授权范围里有特殊含义。文件名中的 workspace 是普通目录。
    let file_target = matches!(action.resource.as_str(), "fs" | "lsp" | "vcs");
    if file_target
        && (action.target.trim() != action.target
            || crate::manifest::normalize_rel_path(&action.target).as_deref()
                != Some(&action.target))
    {
        return (Decision::Deny, "INVALID_TARGET");
    }
    // 必须先在清单中声明并覆盖目标范围
    let declared_in_manifest = ctx.manifest_capabilities.iter().any(|c| {
        c.resource == action.resource
            && c.action == action.action
            && scope_list_matches(&c.scope, &action.target, file_target)
    });
    if !declared_in_manifest {
        return (Decision::Deny, "NOT_DECLARED_IN_MANIFEST");
    }

    // 匹配严格绑定当前用户、规范工作区、来源、插件 ID、内容摘要与目标范围的有效授权
    let mut matched_allow = false;
    for grant in &ctx.grants {
        if grant.revoked {
            continue;
        }
        if grant.user_id != ctx.user_id
            || grant.workspace != ctx.workspace
            || grant.source != ctx.package.source
            || grant.plugin_id != ctx.package.id
            || grant.content_sha256 != ctx.package.content_sha256
            || grant.resource != action.resource
            || grant.action != action.action
        {
            continue;
        }
        if scope_list_matches(&grant.scope, &action.target, file_target) {
            match grant.effect {
                GrantEffect::Deny => return (Decision::Deny, "EXPLICIT_GRANT_DENY"),
                GrantEffect::Allow => matched_allow = true,
            }
        }
    }

    if matched_allow {
        return (Decision::Allow, "GRANT_ALLOWED");
    }
    if ctx.interactive {
        (Decision::Ask, "GRANT_REQUIRED")
    } else {
        (Decision::Deny, "HEADLESS_ASK_DENIED")
    }
}

fn is_mutating_action(resource: &str, action: &str) -> bool {
    matches!(
        (resource, action),
        ("fs", "write" | "delete")
            | ("vcs", "write")
            | ("proc", "exec")
            | ("net", "fetch")
            | ("hook", "intercept")
            | ("agent", "spawn")
    )
}

pub fn scope_within(declared: &[String], requested: &[String]) -> bool {
    if requested.is_empty() {
        return false;
    }
    requested.iter().all(|raw_req| {
        let req = raw_req.trim().replace('\\', "/");
        if req.is_empty() || req.ends_with('/') || req.split('/').any(|s| s == "..") {
            return false;
        }
        let req_s = req.strip_prefix("workspace/").unwrap_or(&req);
        if req_s.trim_matches('/').is_empty() {
            return false;
        }
        declared.iter().any(|raw_decl| {
            let decl = raw_decl.trim().replace('\\', "/");
            if decl.is_empty() {
                return false;
            }
            let decl_s = decl.strip_prefix("workspace/").unwrap_or(&decl);
            if matches!(decl.as_str(), "*" | "**") {
                return true;
            }
            if matches!(req.as_str(), "*" | "**") {
                return false;
            }
            if decl.starts_with("workspace/") && !req.starts_with("workspace/") {
                return false;
            }
            if decl_s == "**" {
                return true;
            }
            if let Some(req_prefix) = req_s.strip_suffix("/**") {
                if let Some(decl_prefix) = decl_s.strip_suffix("/**") {
                    return req_prefix == decl_prefix
                        || req_prefix.starts_with(&format!("{decl_prefix}/"));
                }
                return false;
            }
            if req_s.contains('*') || req_s.contains('?') {
                if decl_s == req_s {
                    return true;
                }
                if let Some(decl_prefix) = decl_s.strip_suffix("/**") {
                    return req_s == decl_prefix || req_s.starts_with(&format!("{decl_prefix}/"));
                }
                return false;
            }
            glob_match(decl_s, req_s)
        })
    })
}

fn scope_list_matches(scopes: &[String], target: &str, workspace: bool) -> bool {
    scopes.iter().any(|pattern| {
        if workspace {
            let pat = pattern.replace('\\', "/");
            glob_match(pat.strip_prefix("workspace/").unwrap_or(&pat), target)
        } else {
            !pattern.is_empty() && glob_match(pattern, target)
        }
    })
}

/// 同时检查程序和参数，不能从两条不同的声明拼出一条许可。
pub fn allows_command(caps: &[CapabilityDecl], program: &str, args: &[String]) -> bool {
    caps.iter().any(|c| {
        c.resource == "proc"
            && c.action == "exec"
            && scope_list_matches(&c.scope, program, false)
            && (c.args_allow.is_empty() || args.iter().all(|arg| c.args_allow.contains(arg)))
    })
}

fn glob_match(pattern: &str, text: &str) -> bool {
    if pattern == "*" || pattern == "**" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix("/**") {
        return text == prefix || text.starts_with(&format!("{prefix}/"));
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::scope_within;

    #[test]
    fn scope_within_rejects_empty_workspace_trailing_slash() {
        let declared = vec!["workspace/**".to_string()];
        assert!(!scope_within(&declared, &["workspace/".to_string()]));
        assert!(!scope_within(&declared, &["workspace///".to_string()]));
        assert!(!scope_within(&declared, &["*".to_string()]));
        assert!(scope_within(&declared, &["workspace/src/**".to_string()]));
        assert!(!scope_within(
            &["workspace/src/**".to_string()],
            &["workspace/**".to_string()]
        ));
    }
}
