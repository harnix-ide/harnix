//! 动态工具懒加载与 `tool_search`（参考 Anthropic Claude Code Deferred Tool Loading）。
//!
//! 解决问题：
//! - 接入多个 MCP 服务（数十至上百工具）时，全量把每个工具的完整 JSON Schema 塞进每轮模型请求会白烧上万 Token，且明显降低选工具准确率。
//! - 超过阈值时，自动把 MCP 扩展工具转入延迟加载表：启动仅在系统提示词放极短工具目录 + `tool_search` 工具；
//!   模型调用 `tool_search(query / select)` 后，动态将命中工具的完整 `ToolSpec` 装入本轮活跃工具集并缓存至会话结束。

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::compaction::estimate_tool_specs_tokens;
use crate::provider::ToolSpec;

/// MCP 扩展工具超过该数量或 Schema 估算超过该 Token 数时，自动启用延迟加载。
pub const DEFER_MCP_TOOL_COUNT_THRESHOLD: usize = 8;
pub const DEFER_MCP_SCHEMA_TOKENS_THRESHOLD: u64 = 2_000;

/// 构建内置 `tool_search` 工具定义（仅在存在延迟加载工具时注入活跃工具集）。
pub fn tool_search_spec() -> ToolSpec {
    ToolSpec {
        name: "tool_search".to_string(),
        description: "按关键词或精确工具名检索并按需加载 `<deferred_tools>` 中的扩展工具（如 MCP 工具）完整参数 Schema；加载后即可在下一轮直接调用该工具。".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "搜索关键词（支持工具名、服务名、功能关键词，或 `select:工具名1,工具名2` 直接加载）"
                },
                "select": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "可选，直接按精确工具名批量加载其完整 Schema"
                },
                "max_results": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 12,
                    "description": "关键词检索最多加载的工具数，默认 5"
                }
            }
        }),
    }
}

/// 单回合/单会话的延迟工具注册表。
#[derive(Debug, Default, Clone)]
pub struct DeferredToolRegistry {
    catalog: Vec<ToolSpec>,
    by_name: HashMap<String, usize>,
    loaded: HashSet<String>,
}

impl DeferredToolRegistry {
    /// 判断给定 MCP 扩展工具列表是否应启用延迟加载；若需要则返回注册表，否则返回空表。
    pub fn from_mcp_specs(mcp_specs: Vec<ToolSpec>) -> (Vec<ToolSpec>, Self) {
        let schema_tokens = estimate_tool_specs_tokens(&mcp_specs);
        if mcp_specs.len() < DEFER_MCP_TOOL_COUNT_THRESHOLD
            && schema_tokens < DEFER_MCP_SCHEMA_TOKENS_THRESHOLD
        {
            return (mcp_specs, Self::default());
        }
        let mut by_name = HashMap::with_capacity(mcp_specs.len());
        for (idx, spec) in mcp_specs.iter().enumerate() {
            by_name.insert(spec.name.clone(), idx);
        }
        (
            Vec::new(),
            Self {
                catalog: mcp_specs,
                by_name,
                loaded: HashSet::new(),
            },
        )
    }

    /// 合并 MCP 与插件工具：插件工具默认进入延迟加载表（提示词只放短名与摘要）。
    pub fn with_plugin_tools(
        mcp_specs: Vec<ToolSpec>,
        plugin_specs: Vec<ToolSpec>,
    ) -> (Vec<ToolSpec>, Self) {
        let (active, mut registry) = Self::from_mcp_specs(mcp_specs);
        registry.register_deferred(plugin_specs);
        (active, registry)
    }

    /// 向延迟加载表中追加扩展工具（按工具名去重）。
    pub fn register_deferred(&mut self, specs: Vec<ToolSpec>) {
        for spec in specs {
            if self.by_name.contains_key(&spec.name) {
                continue;
            }
            let idx = self.catalog.len();
            self.by_name.insert(spec.name.clone(), idx);
            self.catalog.push(spec);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.catalog.is_empty()
    }

    pub fn total_deferred(&self) -> usize {
        self.catalog.len()
    }

    pub fn is_deferred_tool(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }

    /// 如果模型未先调 `tool_search` 就直接调用某个延迟工具，自动将其 Schema 水合到活跃工具集中。
    pub fn hydrate_one(
        &mut self,
        name: &str,
        active_tools: &mut Vec<ToolSpec>,
    ) -> Option<ToolSpec> {
        let &idx = self.by_name.get(name)?;
        let spec = self.catalog[idx].clone();
        if self.loaded.insert(spec.name.clone()) {
            active_tools.push(spec.clone());
        }
        Some(spec)
    }

    /// 生成极简 `<deferred_tools>` 系统提示词索引（每个工具仅占一行名 + 短摘要）。
    pub fn render_catalog_index(&self) -> String {
        if self.catalog.is_empty() {
            return String::new();
        }
        let mut lines = vec![format!(
            "<deferred_tools count=\"{}\">\n以下 {} 个扩展工具已启用按需懒加载（完整参数 Schema 暂未占上下文）。使用前请先调用 `tool_search(query=...)` 或 `tool_search(select=[...])` 加载其参数定义：",
            self.catalog.len(),
            self.catalog.len()
        )];
        for spec in self.catalog.iter().take(120) {
            let short_desc: String = spec
                .description
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .chars()
                .take(72)
                .collect();
            if short_desc.is_empty() {
                lines.push(format!("- {}", spec.name));
            } else {
                lines.push(format!("- {}: {}", spec.name, short_desc));
            }
        }
        if self.catalog.len() > 120 {
            lines.push(format!(
                "- …（其余 {} 个工具请用 tool_search(query=...) 检索）",
                self.catalog.len() - 120
            ));
        }
        lines.push("</deferred_tools>".to_string());
        lines.join("\n")
    }

    /// 执行 `tool_search` 工具调用：按精确 `select` 或关键词打分检索，并把命中的工具动态装入 `active_tools`。
    pub fn search_and_hydrate(
        &mut self,
        args: &Value,
        active_tools: &mut Vec<ToolSpec>,
    ) -> Result<String, String> {
        if self.catalog.is_empty() {
            return Ok(
                "当前会话没有延迟加载的扩展工具，所有可用工具均已在工具列表中。".to_string(),
            );
        }
        let max_results = args
            .get("max_results")
            .and_then(Value::as_u64)
            .unwrap_or(5)
            .clamp(1, 12) as usize;

        let mut exact_names: Vec<String> = args
            .get("select")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let raw_query = args
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let query_str = if let Some(sel) = raw_query.strip_prefix("select:") {
            for part in sel.split([',', ' ']) {
                let name = part.trim();
                if !name.is_empty() && !exact_names.contains(&name.to_string()) {
                    exact_names.push(name.to_string());
                }
            }
            ""
        } else {
            raw_query
        };

        if exact_names.is_empty() && query_str.is_empty() {
            return Err("tool_search 至少需要提供非空 query 或 select".to_string());
        }

        let mut matched: Vec<ToolSpec> = Vec::new();
        let mut missing_exact: Vec<String> = Vec::new();
        for name in &exact_names {
            if let Some(&idx) = self.by_name.get(name) {
                let spec = self.catalog[idx].clone();
                if !matched.iter().any(|m| m.name == spec.name) {
                    matched.push(spec);
                }
            } else {
                missing_exact.push(name.clone());
            }
        }

        if !query_str.is_empty() {
            let tokens = tokenize_tool_query(query_str);
            let q_low = query_str.to_ascii_lowercase();
            let mut scored: Vec<(usize, usize)> = Vec::new();
            for (idx, spec) in self.catalog.iter().enumerate() {
                if matched.iter().any(|m| m.name == spec.name) {
                    continue;
                }
                let score = score_tool_spec(spec, &q_low, &tokens);
                if score > 0 {
                    scored.push((score, idx));
                }
            }
            scored.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| self.catalog[a.1].name.cmp(&self.catalog[b.1].name))
            });
            for (_, idx) in scored.into_iter().take(max_results) {
                matched.push(self.catalog[idx].clone());
            }
        }

        if matched.is_empty() {
            let miss_note = if missing_exact.is_empty() {
                String::new()
            } else {
                format!("（未找到精确名称：{}）", missing_exact.join(", "))
            };
            return Ok(format!(
                "未找到与 `{raw_query}` 匹配的延迟工具{miss_note}。可尝试换更宽泛的关键词或查看 `<deferred_tools>` 列表。"
            ));
        }

        let mut newly_loaded = 0usize;
        let mut lines = Vec::new();
        for spec in &matched {
            if self.loaded.insert(spec.name.clone()) {
                active_tools.push(spec.clone());
                newly_loaded += 1;
            }
            let required = spec
                .input_schema
                .get("required")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let props = spec
                .input_schema
                .get("properties")
                .and_then(Value::as_object)
                .map(|m| m.keys().cloned().collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
            lines.push(format!(
                "- `{}`：{}\n  参数: [{}]{}",
                spec.name,
                spec.description.lines().next().unwrap_or(""),
                props,
                if required.is_empty() {
                    String::new()
                } else {
                    format!("（必填: {required}）")
                }
            ));
        }

        let mut header = format!(
            "已匹配并加载 {} 个工具的完整 Schema（本次新装入 {} 个，已就绪可直接调用）：",
            matched.len(),
            newly_loaded
        );
        if !missing_exact.is_empty() {
            header.push_str(&format!("\n未找到的工具名：{}", missing_exact.join(", ")));
        }
        Ok(format!("{header}\n{}", lines.join("\n")))
    }
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

fn tokenize_tool_query(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cjk_run: Vec<char> = Vec::new();
    let flush_cjk = |run: &mut Vec<char>, out: &mut Vec<String>| {
        if run.is_empty() {
            return;
        }
        if run.len() == 1 {
            out.push(run[0].to_string());
        } else {
            for win in run.windows(2) {
                let mut bg = String::new();
                bg.push(win[0]);
                bg.push(win[1]);
                out.push(bg);
            }
        }
        run.clear();
    };
    for ch in text.chars() {
        if is_cjk_char(ch) {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            cjk_run.push(ch);
        } else if ch.is_alphanumeric() {
            flush_cjk(&mut cjk_run, &mut out);
            if ch.is_uppercase() && !cur.is_empty() && cur.chars().all(|c| c.is_lowercase()) {
                out.push(std::mem::take(&mut cur));
            }
            for lc in ch.to_lowercase() {
                cur.push(lc);
            }
        } else {
            flush_cjk(&mut cjk_run, &mut out);
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        }
    }
    flush_cjk(&mut cjk_run, &mut out);
    if !cur.is_empty() {
        out.push(cur);
    }
    out.sort();
    out.dedup();
    out
}

fn score_tool_spec(spec: &ToolSpec, q_low: &str, tokens: &[String]) -> usize {
    let name_low = spec.name.to_ascii_lowercase();
    let desc_low = spec.description.to_lowercase();
    let prop_names = spec
        .input_schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|m| {
            m.keys()
                .map(|k| k.to_ascii_lowercase())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();

    let mut score = 0usize;
    if name_low == q_low {
        score += 100;
    } else if name_low.contains(q_low) {
        score += 35;
    }
    if desc_low.contains(q_low) {
        score += 15;
    }
    for tok in tokens {
        if tok.is_empty() {
            continue;
        }
        if name_low.contains(tok) {
            score += 14;
        }
        if desc_low.contains(tok) {
            score += 6;
        }
        if prop_names.contains(tok) {
            score += 4;
        }
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_mcp_tool(server: &str, name: &str, desc: &str) -> ToolSpec {
        ToolSpec {
            name: format!("mcp__{server}__{name}"),
            description: desc.to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "repo": { "type": "string" },
                    "title": { "type": "string" }
                },
                "required": ["repo"]
            }),
        }
    }

    #[test]
    fn deferred_registry_activates_above_threshold_and_hydrates_on_search() {
        let small = vec![make_mcp_tool("gh", "list_prs", "List pull requests")];
        let (eager, reg_small) = DeferredToolRegistry::from_mcp_specs(small);
        assert_eq!(eager.len(), 1);
        assert!(reg_small.is_empty());

        let many: Vec<ToolSpec> = (0..10)
            .map(|i| {
                if i == 3 {
                    make_mcp_tool("github", "create_issue", "Create a new GitHub issue")
                } else if i == 7 {
                    make_mcp_tool("slack", "post_message", "发送消息到 Slack 频道")
                } else {
                    make_mcp_tool("jira", &format!("op_{i}"), "Manage Jira board ticket")
                }
            })
            .collect();
        let (eager2, mut reg) = DeferredToolRegistry::from_mcp_specs(many);
        assert!(eager2.is_empty());
        assert_eq!(reg.total_deferred(), 10);
        let idx = reg.render_catalog_index();
        assert!(idx.contains("mcp__github__create_issue"));

        let mut active = vec![tool_search_spec()];
        let out = reg
            .search_and_hydrate(&json!({ "query": "github issue" }), &mut active)
            .unwrap();
        assert!(out.contains("mcp__github__create_issue"), "out={out}");
        assert!(
            active.iter().any(|t| t.name == "mcp__github__create_issue"),
            "tool should be hydrated into active list"
        );
        // 中文复合短语检索（无需空格分词也能命中）
        let zh_out = reg
            .search_and_hydrate(&json!({ "query": "发频道消息" }), &mut active)
            .unwrap();
        assert!(zh_out.contains("mcp__slack__post_message"), "zh={zh_out}");
        // 再次用 select 批量加载不重复插入
        let out2 = reg
            .search_and_hydrate(
                &json!({ "select": ["mcp__github__create_issue", "mcp__slack__post_message"] }),
                &mut active,
            )
            .unwrap();
        assert!(out2.contains("本次新装入 0 个"), "out2={out2}");
        assert_eq!(
            active
                .iter()
                .filter(|t| t.name == "mcp__github__create_issue")
                .count(),
            1
        );
    }
}
