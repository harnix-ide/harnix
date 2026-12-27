//! 插件来源信任判定纯规则（签名核验由服务端执行，本模块仅做策略决策）。

use serde::{Deserialize, Serialize};

/// 宿主确定的插件来源类别（不由插件清单自报）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SourceKind {
    Official,
    Enterprise,
    ThirdParty,
    LocalDev,
}

/// 宿主观测到的插件来源与内容摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub kind: SourceKind,
    pub canonical_source: String,
    pub content_sha256: String,
}

/// 管理员和用户当前生效的来源信任策略。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcePolicy {
    /// 管理员开启强制验签后，所有来源（含开发模式）都必须验签通过。
    pub require_signature: bool,
    /// 当前工作区是否显式开启了开发模式（仅影响 `LocalDev`）。
    pub allow_dev_mode: bool,
    /// 用户此前已明确确认的规范来源（仅同来源 + 同摘要可免重复询问）。
    pub confirmed_source: Option<String>,
    /// 用户此前已明确确认的内容摘要。
    pub confirmed_digest: Option<String>,
}

impl SourcePolicy {
    fn is_confirmed_for(&self, origin: &Origin) -> bool {
        self.confirmed_source.as_deref() == Some(origin.canonical_source.as_str())
            && self.confirmed_digest.as_deref() == Some(origin.content_sha256.as_str())
    }
}

/// 服务端针对实际文件执行 Ed25519 验签后的结构化结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verification {
    Valid { publisher: String },
    Missing,
    Invalid { reason: String },
    PublisherMismatch { expected: String, actual: String },
    DigestMismatch,
}

/// 来源信任决策。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrustDecision {
    Allow,
    Ask,
    Deny { code: String, reason: String },
}

/// 按来源类别、宿主策略和服务端验签结果决定是否允许加载或需要用户确认。
pub fn evaluate_source(
    policy: &SourcePolicy,
    origin: &Origin,
    verification: Verification,
) -> TrustDecision {
    // 1. 只要提供了签名却验签失败、发布者不匹配或摘要不匹配，一律拒绝，绝不回退为无签名
    match &verification {
        Verification::Invalid { reason } => {
            return TrustDecision::Deny {
                code: "SIGNATURE_INVALID".to_string(),
                reason: format!("签名验证失败: {reason}"),
            };
        }
        Verification::PublisherMismatch { expected, actual } => {
            return TrustDecision::Deny {
                code: "PUBLISHER_MISMATCH".to_string(),
                reason: format!("签名发布者不匹配：期望 `{expected}`，实际 `{actual}`"),
            };
        }
        Verification::DigestMismatch => {
            return TrustDecision::Deny {
                code: "DIGEST_MISMATCH".to_string(),
                reason: "插件包内容摘要与预期不一致，可能已被篡改".to_string(),
            };
        }
        Verification::Valid { .. } | Verification::Missing => {}
    }

    // 2. 有效签名场景：检查开发模式策略即可放行
    if matches!(verification, Verification::Valid { .. }) {
        if origin.kind == SourceKind::LocalDev && !policy.allow_dev_mode {
            return TrustDecision::Deny {
                code: "DEV_MODE_DISABLED".to_string(),
                reason: "当前工作区未启用本地开发模式，拒绝加载开发目录插件".to_string(),
            };
        }
        return TrustDecision::Allow;
    }

    // 3. 缺签名场景：官方、企业以及开启强制验签时一律拒绝（强制验签不豁免开发包）
    if policy.require_signature {
        return TrustDecision::Deny {
            code: "SIGNATURE_REQUIRED".to_string(),
            reason: "当前策略要求所有插件必须通过签名校验".to_string(),
        };
    }

    match origin.kind {
        SourceKind::Official => TrustDecision::Deny {
            code: "OFFICIAL_SIGNATURE_REQUIRED".to_string(),
            reason: "官方来源插件必须提供有效的官方发行签名".to_string(),
        },
        SourceKind::Enterprise => TrustDecision::Deny {
            code: "ENTERPRISE_SIGNATURE_REQUIRED".to_string(),
            reason: "企业来源插件必须提供有效的企业信任签名".to_string(),
        },
        SourceKind::LocalDev => {
            if !policy.allow_dev_mode {
                TrustDecision::Deny {
                    code: "DEV_MODE_DISABLED".to_string(),
                    reason: "当前工作区未启用本地开发模式".to_string(),
                }
            } else if policy.is_confirmed_for(origin) {
                TrustDecision::Allow
            } else {
                TrustDecision::Ask
            }
        }
        SourceKind::ThirdParty => {
            if policy.is_confirmed_for(origin) {
                TrustDecision::Allow
            } else {
                TrustDecision::Ask
            }
        }
    }
}
