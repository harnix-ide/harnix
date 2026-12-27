//! 任务级 Token 与费用预算熔断护栏（对标 Claude Code `--max-budget-usd`）。
//! 按模型费率表实时估算输入/输出/缓存命中费用，在 80% 软提醒、100% 硬熔断，防止失控循环打穿额度。

use serde::{Deserialize, Serialize};

/// 单任务/单会话预算策略。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BudgetPolicy {
    /// 单任务累计总 Token（输入 + 输出）硬上限；`None` 表示不限。
    #[serde(default)]
    pub max_total_tokens: Option<u64>,
    /// 单任务预估费用（美元）硬上限；`None` 表示不限。
    #[serde(default)]
    pub max_budget_usd: Option<f64>,
    /// 软提醒比例阈值（1..=99，默认 80%）。
    #[serde(default = "default_warn_ratio_pct")]
    pub warn_ratio_pct: u8,
}

const fn default_warn_ratio_pct() -> u8 {
    80
}

impl BudgetPolicy {
    pub fn is_active(&self) -> bool {
        self.max_total_tokens.is_some_and(|v| v > 0)
            || self
                .max_budget_usd
                .is_some_and(|v| v.is_finite() && v > 0.0)
    }

    pub fn effective_warn_ratio(&self) -> f64 {
        let pct = if self.warn_ratio_pct == 0 {
            80
        } else {
            self.warn_ratio_pct.clamp(50, 99)
        };
        f64::from(pct) / 100.0
    }
}

/// 预算检查结论。
#[derive(Debug, Clone, PartialEq)]
pub enum BudgetCheckOutcome {
    Ok {
        estimated_cost_usd: f64,
        total_tokens: u64,
    },
    SoftWarning {
        estimated_cost_usd: f64,
        total_tokens: u64,
        ratio: f64,
        message: String,
    },
    HardExceeded {
        estimated_cost_usd: f64,
        total_tokens: u64,
        message: String,
    },
}

/// 每百万 Token 的参考单价（美元）。
#[derive(Debug, Clone, Copy)]
struct ModelRatesPerMillion {
    input: f64,
    output: f64,
    cache_read: f64,
    cache_write: f64,
}

fn rates_for_model(model: &str) -> ModelRatesPerMillion {
    let m = model.trim().to_ascii_lowercase();
    if m.contains("claude") {
        if m.contains("opus") {
            return ModelRatesPerMillion {
                input: 15.0,
                output: 75.0,
                cache_read: 1.5,
                cache_write: 18.75,
            };
        }
        if m.contains("haiku") {
            return ModelRatesPerMillion {
                input: 0.8,
                output: 4.0,
                cache_read: 0.08,
                cache_write: 1.0,
            };
        }
        return ModelRatesPerMillion {
            input: 3.0,
            output: 15.0,
            cache_read: 0.3,
            cache_write: 3.75,
        };
    }
    if m.contains("deepseek") {
        if m.contains("reasoner") || m.contains("r1") {
            return ModelRatesPerMillion {
                input: 0.55,
                output: 2.19,
                cache_read: 0.14,
                cache_write: 0.55,
            };
        }
        return ModelRatesPerMillion {
            input: 0.27,
            output: 1.10,
            cache_read: 0.07,
            cache_write: 0.27,
        };
    }
    if m.contains("gpt-5") || m.contains("o3") || m.contains("gpt-4.1") || m.contains("gpt-4o") {
        if m.contains("mini") || m.contains("nano") {
            return ModelRatesPerMillion {
                input: 0.4,
                output: 1.6,
                cache_read: 0.1,
                cache_write: 0.4,
            };
        }
        return ModelRatesPerMillion {
            input: 2.5,
            output: 10.0,
            cache_read: 0.625,
            cache_write: 2.5,
        };
    }
    if m.contains("gemini") {
        if m.contains("flash") {
            return ModelRatesPerMillion {
                input: 0.3,
                output: 2.5,
                cache_read: 0.075,
                cache_write: 0.3,
            };
        }
        return ModelRatesPerMillion {
            input: 1.25,
            output: 10.0,
            cache_read: 0.31,
            cache_write: 1.25,
        };
    }
    if m.contains("ollama") || m.contains("llama") || m.contains("local") {
        return ModelRatesPerMillion {
            input: 0.0,
            output: 0.0,
            cache_read: 0.0,
            cache_write: 0.0,
        };
    }
    ModelRatesPerMillion {
        input: 2.0,
        output: 8.0,
        cache_read: 0.5,
        cache_write: 2.0,
    }
}

fn is_anthropic_model(model: &str) -> bool {
    model.trim().to_ascii_lowercase().contains("claude")
}

/// 按模型费率表估算累计费用（美元）。
/// - Anthropic（Claude）：`input_tokens` 本身不含 `cache_read_tokens`，三类输入分量独立计价；
/// - OpenAI / DeepSeek / Gemini：`prompt_tokens` 已包含 `cache_read_tokens`，需先扣除避免重复计价。
pub fn estimate_cost_usd(
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
) -> f64 {
    let r = rates_for_model(model);
    let non_cached_in = if is_anthropic_model(model) {
        input_tokens
    } else {
        input_tokens.saturating_sub(cache_read_tokens)
    };
    let cost = (non_cached_in as f64) * r.input
        + (output_tokens as f64) * r.output
        + (cache_read_tokens as f64) * r.cache_read
        + (cache_write_tokens as f64) * r.cache_write;
    cost / 1_000_000.0
}

/// 评估当前任务累计用量是否触发软提醒或硬熔断。
pub fn check_budget(
    policy: &BudgetPolicy,
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    already_warned: bool,
) -> BudgetCheckOutcome {
    let total_tokens = if is_anthropic_model(model) {
        input_tokens
            .saturating_add(output_tokens)
            .saturating_add(cache_read_tokens)
            .saturating_add(cache_write_tokens)
    } else {
        input_tokens.saturating_add(output_tokens)
    };
    let cost_usd = estimate_cost_usd(
        model,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
    );
    if !policy.is_active() {
        return BudgetCheckOutcome::Ok {
            estimated_cost_usd: cost_usd,
            total_tokens,
        };
    }

    if let Some(max_tok) = policy.max_total_tokens.filter(|v| *v > 0)
        && total_tokens >= max_tok
    {
        return BudgetCheckOutcome::HardExceeded {
            estimated_cost_usd: cost_usd,
            total_tokens,
            message: format!(
                "已触及单任务 Token 预算熔断上限（已用 {total_tokens} / 上限 {max_tok} tokens，估算费用 ${cost_usd:.4}），已安全暂停任务并保留当前进度。"
            ),
        };
    }
    if let Some(max_usd) = policy.max_budget_usd.filter(|v| v.is_finite() && *v > 0.0)
        && cost_usd >= max_usd
    {
        return BudgetCheckOutcome::HardExceeded {
            estimated_cost_usd: cost_usd,
            total_tokens,
            message: format!(
                "已触及单任务费用预算熔断上限（估算已用 ${cost_usd:.4} / 上限 ${max_usd:.4}，累计 {total_tokens} tokens），已安全暂停任务并保留当前进度。"
            ),
        };
    }

    if !already_warned {
        let warn_ratio = policy.effective_warn_ratio();
        let tok_ratio = policy
            .max_total_tokens
            .filter(|v| *v > 0)
            .map(|m| (total_tokens as f64) / (m as f64))
            .unwrap_or(0.0);
        let usd_ratio = policy
            .max_budget_usd
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|m| cost_usd / m)
            .unwrap_or(0.0);
        let peak_ratio = tok_ratio.max(usd_ratio);
        if peak_ratio >= warn_ratio {
            let pct = (peak_ratio * 100.0).round() as u64;
            return BudgetCheckOutcome::SoftWarning {
                estimated_cost_usd: cost_usd,
                total_tokens,
                ratio: peak_ratio,
                message: format!(
                    "[预算提醒] 当前任务已消耗约 {pct}% 预算（累计 {total_tokens} tokens，估算 ${cost_usd:.4}）。请立即收敛修改、避免多余探索，尽快完成核心验证并输出结论。"
                ),
            };
        }
    }

    BudgetCheckOutcome::Ok {
        estimated_cost_usd: cost_usd,
        total_tokens,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_soft_warning_and_hard_fuse_behave_accurately() {
        let policy = BudgetPolicy {
            max_total_tokens: Some(100_000),
            max_budget_usd: Some(0.50),
            warn_ratio_pct: 80,
        };
        assert!(matches!(
            check_budget(&policy, "deepseek-chat", 40_000, 10_000, 0, 0, false),
            BudgetCheckOutcome::Ok { .. }
        ));
        assert!(matches!(
            check_budget(&policy, "deepseek-chat", 72_000, 10_000, 0, 0, false),
            BudgetCheckOutcome::SoftWarning { .. }
        ));
        assert!(matches!(
            check_budget(&policy, "deepseek-chat", 72_000, 10_000, 0, 0, true),
            BudgetCheckOutcome::Ok { .. }
        ));
        assert!(matches!(
            check_budget(&policy, "deepseek-chat", 90_000, 15_000, 0, 0, true),
            BudgetCheckOutcome::HardExceeded { .. }
        ));
        let res = check_budget(&policy, "claude-sonnet-4-6", 20_000, 35_000, 0, 0, true);
        assert!(
            matches!(res, BudgetCheckOutcome::HardExceeded { .. }),
            "res={res:?}"
        );
        // Claude 独立口径（cache_read > input_tokens 时不会把 non_cached_in 减成 0，且 total_tokens 计入缓存 Token）
        let claude_cost = estimate_cost_usd("claude-sonnet-4-6", 10_000, 0, 50_000, 0);
        assert!(
            (claude_cost - 0.045).abs() < 1e-6,
            "claude_cost={claude_cost}"
        );
        let claude_tok_fuse = check_budget(
            &BudgetPolicy {
                max_total_tokens: Some(50_000),
                max_budget_usd: None,
                warn_ratio_pct: 80,
            },
            "claude-sonnet-4-6",
            2_000,
            1_000,
            60_000,
            0,
            false,
        );
        assert!(
            matches!(
                claude_tok_fuse,
                BudgetCheckOutcome::HardExceeded {
                    total_tokens: 63_000,
                    ..
                }
            ),
            "claude_tok_fuse={claude_tok_fuse:?}"
        );
    }
}
