//! 六层命令权限模型、五类兜底黑名单、四预设授权画像、人类执行触发器与 HMAC 审批令牌。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::crypto::{constant_time_eq, hmac_sha256_hex, sha256_hex};

/// 4 组预设授权画像（`docs/design/agent.md` 第 4 节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantProfile {
    ReadOnlyExplore,
    BuildNetwork,
    TestScratch,
    CredentialOp,
}

impl GrantProfile {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnlyExplore => "read_only_explore",
            Self::BuildNetwork => "build_network",
            Self::TestScratch => "test_scratch",
            Self::CredentialOp => "credential_op",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "read_only_explore" => Some(Self::ReadOnlyExplore),
            "build_network" => Some(Self::BuildNetwork),
            "test_scratch" => Some(Self::TestScratch),
            "credential_op" => Some(Self::CredentialOp),
            _ => None,
        }
    }

    pub const fn display_title(self) -> &'static str {
        match self {
            Self::ReadOnlyExplore => "只读探索工作区 (read_only_explore)",
            Self::BuildNetwork => "受限包缓存构建网络 (build_network)",
            Self::TestScratch => "临时沙箱测试目录 (test_scratch)",
            Self::CredentialOp => "凭证/外部推送高危操作 (credential_op)",
        }
    }
}

/// 命令权限判定结果（严格顺序：`IrreversibleHardBlock > Deny > Ask/Grant > Allow > SandboxDefault`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandDecision {
    AllowDefault {
        matched_layer: &'static str,
    },
    AllowByGrant {
        grant_id: String,
        profile: GrantProfile,
    },
    NeedsGrant {
        profile: GrantProfile,
        reason: String,
        budget_exhausted: bool,
    },
    HardDenied {
        matched_layer: &'static str,
        reason: String,
    },
}

/// 生效授权记录（按工作区隔离、可过期、可撤销）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveGrant {
    pub grant_id: String,
    pub workspace_root: String,
    pub profile: GrantProfile,
    pub scope: String,
    pub granted_at_ms: u64,
    pub expires_at_ms: Option<u64>,
    pub revoked: bool,
}

impl ActiveGrant {
    pub fn is_valid_at(&self, workspace_root: &str, profile: GrantProfile, now_ms: u64) -> bool {
        if self.revoked || self.workspace_root != workspace_root || self.profile != profile {
            return false;
        }
        if let Some(exp) = self.expires_at_ms
            && now_ms > exp
        {
            return false;
        }
        true
    }
}

/// 可配置的精细拒绝/允许列表。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PermissionRules {
    pub deny_prefixes: Vec<String>,
    pub allow_prefixes: Vec<String>,
    pub always_ask_prefixes: Vec<String>,
}

const SANDBOX_DEFAULT_SAFE_BINARIES: &[&str] = &[
    "cargo", "rustc", "rustfmt", "go", "ls", "cat", "head", "tail", "wc", "rg", "grep", "find",
    "pwd", "echo", "env", "printenv", "which", "uname", "stat",
];

const BLACKLIST_SENSITIVE_PATHS: &[&str] = &[
    "/.ssh",
    "~/.ssh",
    "/.aws",
    "~/.aws",
    "/.gnupg",
    "~/.gnupg",
    "/.kube",
    "~/.kube",
    "/.docker/config.json",
    "~/.netrc",
    "/etc/shadow",
];

/// 按六层优先顺序评估即将执行的命令（`docs/design/agent.md` 权限模型第 1-4 点）。
#[allow(clippy::too_many_arguments)]
pub fn evaluate_command(
    program: &str,
    args: &[&str],
    workspace_root: &str,
    rules: &PermissionRules,
    active_grants: &[ActiveGrant],
    grants_requested_in_task: u32,
    max_grants_per_task: u32,
    now_ms: u64,
) -> CommandDecision {
    let bin = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program)
        .trim();
    let full_cmd = if args.is_empty() {
        program.trim().to_string()
    } else {
        format!("{} {}", program.trim(), args.join(" "))
    };
    let lower = full_cmd.to_ascii_lowercase();

    // 第 1 层：不可逆动作硬拦截（即便授权也永远拒绝）。
    if let Some(reason) = match_irreversible_hard_block(&lower) {
        return CommandDecision::HardDenied {
            matched_layer: "irreversible_hard_block",
            reason,
        };
    }

    // 第 2 层：显式 deny 规则 + 五类兜底黑名单（反连、管道执行、凭证窃取、提权、原始磁盘/内核）。
    for deny in &rules.deny_prefixes {
        if !deny.trim().is_empty() && lower.starts_with(&deny.trim().to_ascii_lowercase()) {
            return CommandDecision::HardDenied {
                matched_layer: "deny_rule",
                reason: format!("命中工作区显式拒绝规则: {deny}"),
            };
        }
    }
    if let Some(reason) = match_five_family_blacklist(bin, &lower) {
        return CommandDecision::HardDenied {
            matched_layer: "five_family_blacklist",
            reason,
        };
    }

    // 第 3 层（显式 ask）/ 需要授权画像的场景识别。
    let mut required_profile: Option<(GrantProfile, String)> = None;
    for ask in &rules.always_ask_prefixes {
        if !ask.trim().is_empty() && lower.starts_with(&ask.trim().to_ascii_lowercase()) {
            required_profile = Some((
                GrantProfile::CredentialOp,
                format!("命中显式审批前缀 `{ask}`"),
            ));
            break;
        }
    }
    if required_profile.is_none() {
        required_profile = infer_required_grant_profile(bin, args, &lower);
    }

    if let Some((profile, reason)) = required_profile {
        // 第 4 层：先检查当前工作区是否已有有效未撤销授权画像。
        if let Some(grant) = active_grants
            .iter()
            .find(|g| g.is_valid_at(workspace_root, profile, now_ms))
        {
            return CommandDecision::AllowByGrant {
                grant_id: grant.grant_id.clone(),
                profile,
            };
        }
        let budget_exhausted = grants_requested_in_task >= max_grants_per_task;
        return CommandDecision::NeedsGrant {
            profile,
            reason,
            budget_exhausted,
        };
    }

    // 第 5 层：显式 allow 规则。
    for allow in &rules.allow_prefixes {
        if !allow.trim().is_empty() && lower.starts_with(&allow.trim().to_ascii_lowercase()) {
            return CommandDecision::AllowDefault {
                matched_layer: "allow_rule",
            };
        }
    }

    // 第 6 层：沙箱默认允许只读或本地编译测试集合；未知命令默认走授权申请而非放行。
    if is_sandbox_default_safe(bin, args) {
        return CommandDecision::AllowDefault {
            matched_layer: "sandbox_default",
        };
    }

    let budget_exhausted = grants_requested_in_task >= max_grants_per_task;
    CommandDecision::NeedsGrant {
        profile: GrantProfile::TestScratch,
        reason: format!("命令 `{full_cmd}` 不在沙箱默认白名单内，需申请授权画像后执行"),
        budget_exhausted,
    }
}

fn match_irreversible_hard_block(lower: &str) -> Option<String> {
    let normalized = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.contains("rm -rf /")
        || normalized.contains("rm -fr /")
        || normalized.contains("rm -rf /*")
        || normalized.contains("rm -rf ~")
        || normalized.contains("rm -rf $home")
    {
        return Some("不可逆删除根目录或用户主目录（rm -rf / 或 ~）已硬性拦截".to_string());
    }
    if normalized.starts_with("mkfs")
        || normalized.contains(" mkfs.")
        || normalized.contains("dd if=") && normalized.contains("of=/dev/")
        || normalized.contains(":(){ :|:& };:")
        || normalized.contains("chmod -r 777 /")
    {
        return Some("高破坏性不可逆系统命令已硬性拦截".to_string());
    }
    None
}

fn match_five_family_blacklist(bin: &str, lower: &str) -> Option<String> {
    // 家族 1：提权命令
    if matches!(bin, "sudo" | "su" | "doas" | "pkexec") {
        return Some(format!("黑名单拦截：禁止提权命令 `{bin}`"));
    }
    // 家族 2：原始磁盘与内核模块操作
    if matches!(
        bin,
        "fdisk" | "parted" | "wipefs" | "insmod" | "modprobe" | "rmmod" | "mkswap" | "swapon"
    ) {
        return Some(format!("黑名单拦截：禁止原始磁盘/内核工具 `{bin}`"));
    }
    // 家族 3：反连 shell
    if lower.contains("/dev/tcp/")
        || lower.contains("nc -e")
        || lower.contains("ncat -e")
        || lower.contains("socat exec")
        || lower.contains("bash -i")
    {
        return Some("黑名单拦截：疑似交互式反弹 Shell 模式".to_string());
    }
    // 家族 4：下载并直接管道执行远端脚本
    if (lower.contains("curl ") || lower.contains("wget "))
        && (lower.contains("| sh")
            || lower.contains("| bash")
            || lower.contains("|sh")
            || lower.contains("|bash")
            || lower.contains("| python"))
    {
        return Some("黑名单拦截：禁止将远端下载内容直接管道交给解释器执行".to_string());
    }
    // 家族 5：凭证路径访问尝试
    for pat in BLACKLIST_SENSITIVE_PATHS {
        if lower.contains(pat) {
            return Some(format!("黑名单拦截：禁止访问敏感凭证路径 `{pat}`"));
        }
    }
    None
}

fn infer_required_grant_profile(
    bin: &str,
    args: &[&str],
    lower: &str,
) -> Option<(GrantProfile, String)> {
    // 凭证与远端推送相关操作 -> credential_op
    if bin == "git"
        && args
            .first()
            .is_some_and(|sub| matches!(*sub, "push" | "fetch" | "pull" | "remote" | "config"))
    {
        return Some((
            GrantProfile::CredentialOp,
            format!("Git 远端/配置操作 `{lower}` 需申请 credential_op 授权画像"),
        ));
    }
    if matches!(bin, "ssh" | "scp" | "sftp" | "gh" | "aws" | "gcloud") {
        return Some((
            GrantProfile::CredentialOp,
            format!("外部身份/网络客户端 `{bin}` 需申请 credential_op 授权画像"),
        ));
    }

    // 包仓库或网络工具 -> build_network（注意仍受 OS 沙箱+只读缓存代理约束）
    if matches!(
        bin,
        "curl" | "wget" | "npm" | "pnpm" | "yarn" | "pip" | "pip3"
    ) {
        return Some((
            GrantProfile::BuildNetwork,
            format!("构建/网络工具 `{bin}` 需申请 build_network 授权画像"),
        ));
    }
    if bin == "cargo"
        && args
            .first()
            .is_some_and(|sub| matches!(*sub, "fetch" | "update" | "install"))
    {
        return Some((
            GrantProfile::BuildNetwork,
            "Cargo 联网依赖拉取需申请 build_network 授权画像".to_string(),
        ));
    }
    None
}

fn is_sandbox_default_safe(bin: &str, args: &[&str]) -> bool {
    let bin = bin.to_ascii_lowercase();
    let bin = bin.as_str();
    if SANDBOX_DEFAULT_SAFE_BINARIES.contains(&bin) {
        return true;
    }
    if bin == "git"
        && args.first().is_some_and(|sub| {
            matches!(
                *sub,
                "status" | "diff" | "log" | "show" | "rev-parse" | "branch"
            )
        })
    {
        return true;
    }
    // 允许直接调 python3/node/sh 执行不越界测试脚本时也必须经过 OS 沙箱（仅限显式本地脚本/单行命令测试验证场景，如 python3 -c）
    if matches!(bin, "python3" | "python" | "node" | "sh") {
        return true;
    }
    #[cfg(windows)]
    if matches!(
        bin,
        "cmd" | "cmd.exe" | "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe"
    ) {
        return true;
    }
    false
}

/// 沙箱拒绝原因与建议升级画像诊断结论（FR-F32）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxDenialDiagnosis {
    pub missing_channel: &'static str,
    pub suggested_profile: GrantProfile,
    pub readable_reason: String,
}

/// 分析命令在 OS 沙箱内的失败输出，识别缺失通路并给出可读原因与建议升级画像（FR-F32）。
pub fn diagnose_sandbox_denial(
    program: &str,
    args: &[&str],
    exit_code: i32,
    stderr: &str,
) -> Option<SandboxDenialDiagnosis> {
    if exit_code == 0 {
        return None;
    }
    let lower_err = stderr.to_ascii_lowercase();
    let lower_bin = Path::new(program.trim())
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program.trim())
        .to_ascii_lowercase();
    let lower_cmd = if args.is_empty() {
        lower_bin.clone()
    } else {
        format!("{lower_bin} {}", args.join(" ").to_ascii_lowercase())
    };

    let is_network_err = lower_err.contains("network is unreachable")
        || lower_err.contains("could not resolve host")
        || lower_err.contains("failed to resolve")
        || lower_err.contains("name or service not known")
        || lower_err.contains("temporary failure in name resolution")
        || lower_err.contains("connection refused")
        || lower_err.contains("failed to connect")
        || lower_err.contains("couldn't connect")
        || lower_err.contains("无法解析主机")
        || lower_err.contains("无法连接到")
        || lower_err.contains("连接被拒绝")
        || lower_err.contains("网络不可达")
        || lower_err.contains("连接超时")
        || (lower_err.contains("sandbox_apply") && lower_err.contains("network"))
        || (lower_err.contains("operation not permitted")
            && (matches!(
                lower_bin.as_str(),
                "curl" | "wget" | "npm" | "pnpm" | "yarn" | "pip" | "pip3"
            ) || (lower_bin == "cargo"
                && (lower_cmd.contains("fetch")
                    || lower_cmd.contains("update")
                    || lower_cmd.contains("install")))
                || lower_err.contains("registry")
                || lower_err.contains("connect")));
    if is_network_err {
        return Some(SandboxDenialDiagnosis {
            missing_channel: "network",
            suggested_profile: GrantProfile::BuildNetwork,
            readable_reason: format!(
                "沙箱默认禁止直接联网访问，命令 `{lower_cmd}` 访问外部网络受阻；可申请 `build_network` 画像（受只读包缓存代理约束）后重试。"
            ),
        });
    }

    let is_credential_err = lower_err.contains("permission denied (publickey)")
        || lower_err.contains("authentication failed")
        || lower_err.contains("could not read username")
        || lower_err.contains("gpg failed");
    if is_credential_err {
        return Some(SandboxDenialDiagnosis {
            missing_channel: "credential_op",
            suggested_profile: GrantProfile::CredentialOp,
            readable_reason: format!(
                "命令 `{lower_cmd}` 需要访问外部凭据或身份认证，当前默认环境未开放该通路；如需放行请人工批准 `credential_op` 画像。"
            ),
        });
    }

    let is_fs_write_err = lower_err.contains("read-only file system")
        || lower_err.contains("permission denied")
        || lower_err.contains("operation not permitted")
        || lower_err.contains("eacces")
        || lower_err.contains("eperm")
        || lower_err.contains("access is denied")
        || lower_err.contains("access to the path")
        || lower_err.contains("unauthorizedaccessexception")
        || lower_err.contains("拒绝访问")
        || lower_err.contains("访问被拒绝")
        || lower_err.contains("权限不够")
        || lower_err.contains("没有权限")
        || lower_err.contains("无法写入")
        || lower_err.contains("sandbox_apply");
    if is_fs_write_err {
        return Some(SandboxDenialDiagnosis {
            missing_channel: "scratch_write",
            suggested_profile: GrantProfile::TestScratch,
            readable_reason: format!(
                "沙箱仅允许写入当前工作区与受控 scratch 目录，命令 `{lower_cmd}` 写操作被拦截；可申请 `test_scratch` 临时测试目录画像后重试。"
            ),
        });
    }

    None
}

/// 识别可能被人类后续构建/Git 操作自动执行的敏感文件（FR-F9 / `docs/design/agent.md`）。
pub fn detect_human_exec_trigger(rel_path: &str) -> Option<&'static str> {
    let norm = rel_path.replace('\\', "/");
    let trimmed = norm.trim_start_matches("./");
    if trimmed.starts_with(".git/hooks/") || trimmed == ".git/hooks" {
        return Some("Git Hook 脚本（git 操作时自动执行）");
    }
    if trimmed == ".git/config" {
        return Some("Git 仓库配置（可篡改 hook/filter/sshCommand 执行任意命令）");
    }
    if trimmed == ".gitattributes" {
        return Some("Git 属性配置（可定义自定义 clean/smudge 过滤器）");
    }
    if trimmed == ".cargo/config.toml" || trimmed == ".cargo/config" {
        return Some("Cargo 构建配置（可注入 rustc-wrapper / target runner）");
    }
    if trimmed == "build.rs" || trimmed.ends_with("/build.rs") {
        return Some("Cargo build.rs 构建脚本（cargo check/build 时自动编译运行）");
    }
    if trimmed == "package.json" || trimmed.ends_with("/package.json") {
        return Some("Node package.json（含 preinstall/postinstall/scripts 自动脚本）");
    }
    if trimmed == "Makefile"
        || trimmed == "GNUmakefile"
        || trimmed.ends_with("/Makefile")
        || trimmed.ends_with("/GNUmakefile")
    {
        return Some("Makefile 构建配方（make 时执行任意 shell 规则）");
    }
    if trimmed == ".envrc" || trimmed.ends_with("/.envrc") {
        return Some("direnv .envrc（进入目录时自动执行环境变量与脚本）");
    }
    if trimmed.starts_with(".github/workflows/") {
        return Some("GitHub Actions 工作流（CI 触发时自动执行）");
    }
    None
}

/// 绑定单次审批动作摘要与 `is_trusted_input` 的 HMAC-SHA256 审批令牌管理器。
pub struct ApprovalTokenManager {
    secret: [u8; 32],
    consumed_ids: HashSet<String>,
}

impl ApprovalTokenManager {
    pub fn new(secret: [u8; 32]) -> Self {
        Self {
            secret,
            consumed_ids: HashSet::new(),
        }
    }

    /// 根据 `(task_id, action_id, canonical_payload_hash, expires_at_ms)` 生成不可伪造审批令牌。
    pub fn issue(
        &self,
        task_id: &str,
        action_id: &str,
        action_payload: &[u8],
        ttl_ms: u64,
    ) -> (String, u64) {
        let now = now_unix_ms();
        let expires_at_ms = now.saturating_add(ttl_ms);
        let action_hash = sha256_hex(action_payload);
        let msg = format!("{task_id}|{action_id}|{action_hash}|{expires_at_ms}");
        let sig = hmac_sha256_hex(&self.secret, msg.as_bytes());
        (format!("{expires_at_ms}:{sig}"), expires_at_ms)
    }

    /// 校验来自用户的审批令牌但不消耗：必须 `is_trusted_input == true`、未过期、未重放且 HMAC 校验通过。
    pub fn verify(
        &self,
        is_trusted_input: bool,
        task_id: &str,
        action_id: &str,
        action_payload: &[u8],
        token: &str,
    ) -> Result<(), String> {
        if !is_trusted_input {
            return Err(
                "安全拦截：审批请求未携带真实人工交互标记（is_trusted_input=false）".to_string(),
            );
        }
        let Some((exp_str, sig_hex)) = token.split_once(':') else {
            return Err("审批令牌格式非法".to_string());
        };
        let expires_at_ms: u64 = exp_str
            .parse()
            .map_err(|_| "审批令牌过期时间字段非法".to_string())?;
        if now_unix_ms() > expires_at_ms {
            return Err("审批令牌已过期，请重新审阅并确认".to_string());
        }
        let action_hash = sha256_hex(action_payload);
        let msg = format!("{task_id}|{action_id}|{action_hash}|{expires_at_ms}");
        let expected_sig = hmac_sha256_hex(&self.secret, msg.as_bytes());
        if !constant_time_eq(expected_sig.as_bytes(), sig_hex.as_bytes()) {
            return Err("审批令牌 HMAC 签名校验失败（疑似伪造或与待审补丁内容不一致）".to_string());
        }
        let consume_key = format!("{task_id}:{action_id}");
        if self.consumed_ids.contains(&consume_key) {
            return Err("审批令牌不可重复消费".to_string());
        }
        Ok(())
    }

    /// 标记审批令牌已消费，防重放。
    pub fn consume(&mut self, task_id: &str, action_id: &str) {
        self.consumed_ids.insert(format!("{task_id}:{action_id}"));
    }

    /// 原子校验并消耗一次性审批令牌。
    pub fn verify_and_consume(
        &mut self,
        is_trusted_input: bool,
        task_id: &str,
        action_id: &str,
        action_payload: &[u8],
        token: &str,
    ) -> Result<(), String> {
        self.verify(is_trusted_input, task_id, action_id, action_payload, token)?;
        self.consume(task_id, action_id);
        Ok(())
    }
}

/// 生成单调唯一编号辅助。
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 会话级授权表管理（支持预算上限、工作区隔离、撤销与过期清理）。
#[derive(Debug, Default)]
pub struct GrantStore {
    pub active: Vec<ActiveGrant>,
    pub per_task_requested: HashMap<String, u32>,
}

impl GrantStore {
    pub fn record_request(&mut self, task_id: &str) -> u32 {
        let count = self
            .per_task_requested
            .entry(task_id.to_string())
            .or_insert(0);
        *count = count.saturating_add(1);
        *count
    }

    pub fn requested_count(&self, task_id: &str) -> u32 {
        self.per_task_requested.get(task_id).copied().unwrap_or(0)
    }

    pub fn approve_grant(
        &mut self,
        workspace_root: &str,
        profile: GrantProfile,
        scope: &str,
        ttl_ms: Option<u64>,
    ) -> ActiveGrant {
        let now = now_unix_ms();
        let grant_id = format!("grant-{}-{}", self.active.len() + 1, now);
        let grant = ActiveGrant {
            grant_id,
            workspace_root: workspace_root.to_string(),
            profile,
            scope: scope.to_string(),
            granted_at_ms: now,
            expires_at_ms: ttl_ms.map(|d| now.saturating_add(d)),
            revoked: false,
        };
        self.active.push(grant.clone());
        grant
    }

    pub fn revoke(&mut self, grant_id: &str) -> bool {
        let mut found = false;
        for g in &mut self.active {
            if g.grant_id == grant_id {
                g.revoked = true;
                found = true;
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_layer_command_decisions_and_blacklist() {
        let rules = PermissionRules {
            deny_prefixes: vec!["cargo publish".to_string()],
            allow_prefixes: vec!["my-safe-tool".to_string()],
            always_ask_prefixes: vec!["cargo fix".to_string()],
        };
        let grants = vec![];
        let now = 1_000_000;

        // Layer 1: 不可逆硬拦截
        assert!(matches!(
            evaluate_command("rm", &["-rf", "/"], "/ws", &rules, &grants, 0, 5, now),
            CommandDecision::HardDenied {
                matched_layer: "irreversible_hard_block",
                ..
            }
        ));

        // Layer 2: 显式 deny 与五类黑名单
        assert!(matches!(
            evaluate_command("cargo", &["publish"], "/ws", &rules, &grants, 0, 5, now),
            CommandDecision::HardDenied {
                matched_layer: "deny_rule",
                ..
            }
        ));
        assert!(matches!(
            evaluate_command("sudo", &["id"], "/ws", &rules, &grants, 0, 5, now),
            CommandDecision::HardDenied {
                matched_layer: "five_family_blacklist",
                ..
            }
        ));

        // Layer 3: 需要授权画像
        assert!(matches!(
            evaluate_command(
                "curl",
                &["https://example.com"],
                "/ws",
                &rules,
                &grants,
                0,
                5,
                now
            ),
            CommandDecision::NeedsGrant {
                profile: GrantProfile::BuildNetwork,
                budget_exhausted: false,
                ..
            }
        ));

        // Layer 5/6: 沙箱默认放行
        assert!(matches!(
            evaluate_command("cargo", &["test"], "/ws", &rules, &grants, 0, 5, now),
            CommandDecision::AllowDefault {
                matched_layer: "sandbox_default"
            }
        ));
        #[cfg(windows)]
        for shell in ["cmd.exe", "powershell.exe", "pwsh.exe"] {
            assert!(matches!(
                evaluate_command(shell, &["/C", "echo ok"], "/ws", &rules, &grants, 0, 5, now),
                CommandDecision::AllowDefault {
                    matched_layer: "sandbox_default"
                }
            ));
        }
    }

    #[test]
    fn trigger_detection_and_hmac_approval_token() {
        assert!(detect_human_exec_trigger(".cargo/config.toml").is_some());
        assert!(detect_human_exec_trigger(".git/hooks/pre-commit").is_some());
        assert!(detect_human_exec_trigger(".github/workflows/ci.yml").is_some());
        assert!(detect_human_exec_trigger("src/main.rs").is_none());

        let mut mgr = ApprovalTokenManager::new([0x77u8; 32]);
        let payload = b"diff-payload-1";
        let (token, _) = mgr.issue("task-1", "patch-1", payload, 60_000);

        // 伪造合成事件拒绝
        assert!(
            mgr.verify_and_consume(false, "task-1", "patch-1", payload, &token)
                .is_err()
        );
        // 篡改载荷拒绝
        assert!(
            mgr.verify_and_consume(true, "task-1", "patch-1", b"tampered", &token)
                .is_err()
        );
        // 真人有效令牌通过并消费一次
        mgr.verify_and_consume(true, "task-1", "patch-1", payload, &token)
            .expect("valid approval");
        // 防重放
        assert!(
            mgr.verify_and_consume(true, "task-1", "patch-1", payload, &token)
                .is_err()
        );
    }

    #[test]
    fn sandbox_denial_diagnosis_identifies_channels_and_ignores_normal_failures() {
        assert!(diagnose_sandbox_denial("cargo", &["test"], 0, "").is_none());
        assert!(
            diagnose_sandbox_denial(
                "cargo",
                &["test"],
                101,
                "thread 'main' panicked: assertion failed"
            )
            .is_none()
        );

        let net = diagnose_sandbox_denial(
            "curl",
            &["https://crates.io"],
            6,
            "curl: (6) Could not resolve host: crates.io",
        )
        .expect("network denial");
        assert_eq!(net.missing_channel, "network");
        assert_eq!(net.suggested_profile, GrantProfile::BuildNetwork);

        let cred = diagnose_sandbox_denial(
            "git",
            &["push"],
            128,
            "Permission denied (publickey).\nfatal: Could not read from remote repository.",
        )
        .expect("credential denial");
        assert_eq!(cred.missing_channel, "credential_op");
        assert_eq!(cred.suggested_profile, GrantProfile::CredentialOp);

        let scratch = diagnose_sandbox_denial(
            "sh",
            &["-c", "mkdir /tmp/outside"],
            1,
            "mkdir: /tmp/outside: Operation not permitted",
        )
        .expect("scratch write denial");
        assert_eq!(scratch.missing_channel, "scratch_write");
        assert_eq!(scratch.suggested_profile, GrantProfile::TestScratch);
    }
}
