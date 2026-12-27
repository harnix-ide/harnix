//! 工作区插件贡献目录快照：按插件 ID/类型/本地名建键、消歧短名并保证顺序可重复。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::lifecycle::InstanceRef;
use crate::manifest::{is_valid_local_name, is_valid_plugin_id};

/// 贡献条目分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ContributionKind {
    Command,
    Skill,
    Role,
    Agent,
    Theme,
    Highlight,
    Tool,
    View,
}

/// 处理器执行位置（外部插件禁止注册 `Client` 处理器）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ExecutionSide {
    Client,
    Server,
}

/// 构建目录时的单个贡献输入。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contribution {
    pub plugin_id: String,
    pub kind: ContributionKind,
    pub local_name: String,
    pub title: String,
    pub source_label: String,
    pub side: ExecutionSide,
    pub instance: InstanceRef,
}

/// 目录快照中的规范化条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub full_name: String,
    pub plugin_id: String,
    pub kind: ContributionKind,
    pub local_name: String,
    pub title: String,
    pub source_label: String,
    pub side: ExecutionSide,
    pub instance: InstanceRef,
}

/// 不可变、顺序确定的工作区插件贡献目录。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogSnapshot {
    pub entries: Vec<CatalogEntry>,
    /// 仅保存无歧义的 `(kind, local_name) -> full_name` 映射；同名冲突时只保留全名。
    pub short_names: BTreeMap<(ContributionKind, String), String>,
}

impl CatalogSnapshot {
    pub fn resolve_full(&self, kind: ContributionKind, full_name: &str) -> Option<&CatalogEntry> {
        self.entries
            .iter()
            .find(|e| e.kind == kind && e.full_name == full_name)
    }

    pub fn resolve_short(&self, kind: ContributionKind, local_name: &str) -> Option<&CatalogEntry> {
        let full = self.short_names.get(&(kind, local_name.to_string()))?;
        self.resolve_full(kind, full)
    }
}

/// 目录构建冲突错误。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conflict {
    pub code: String,
    pub message: String,
}

impl Conflict {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for Conflict {}

/// 构造确定性排序的贡献目录快照；全名冲突或插件声明客户端处理器一律报错，短名冲突仅保留全名。
pub fn build_catalog(items: &[Contribution]) -> Result<CatalogSnapshot, Conflict> {
    let mut by_key: BTreeMap<(ContributionKind, String), CatalogEntry> = BTreeMap::new();
    let mut short_counts: BTreeMap<(ContributionKind, String), Vec<String>> = BTreeMap::new();
    let mut seen_full = BTreeSet::new();

    for item in items {
        if item.side == ExecutionSide::Client {
            return Err(Conflict::new(
                "CLIENT_HANDLER_FORBIDDEN",
                format!(
                    "外部插件 `{}` 禁止注册客户端（client）处理器 `{}`",
                    item.plugin_id, item.local_name
                ),
            ));
        }
        if !is_valid_plugin_id(&item.plugin_id) {
            return Err(Conflict::new(
                "INVALID_PLUGIN_ID",
                format!("目录条目包含非法插件 ID `{}`", item.plugin_id),
            ));
        }
        if !is_valid_local_name(&item.local_name) {
            return Err(Conflict::new(
                "INVALID_LOCAL_NAME",
                format!("目录条目包含非法本地名 `{}`", item.local_name),
            ));
        }
        if item.instance.plugin_id != item.plugin_id {
            return Err(Conflict::new(
                "INSTANCE_MISMATCH",
                format!(
                    "贡献 `{}` 的插件 ID `{}` 与实例 `{}` 不一致",
                    item.local_name, item.plugin_id, item.instance.plugin_id
                ),
            ));
        }

        let full_name = format!("{}:{}", item.plugin_id, item.local_name);
        if !seen_full.insert((item.kind, full_name.clone())) {
            return Err(Conflict::new(
                "DUPLICATE_FULL_NAME",
                format!("贡献全名 `{full_name}`（{:?}）发生冲突", item.kind),
            ));
        }

        short_counts
            .entry((item.kind, item.local_name.clone()))
            .or_default()
            .push(full_name.clone());

        by_key.insert(
            (item.kind, full_name.clone()),
            CatalogEntry {
                full_name,
                plugin_id: item.plugin_id.clone(),
                kind: item.kind,
                local_name: item.local_name.clone(),
                title: item.title.clone(),
                source_label: item.source_label.clone(),
                side: item.side,
                instance: item.instance.clone(),
            },
        );
    }

    let entries: Vec<CatalogEntry> = by_key.into_values().collect();
    let mut short_names = BTreeMap::new();
    for (k, mut fulls) in short_counts {
        if fulls.len() == 1 {
            short_names.insert(k, fulls.remove(0));
        }
    }

    Ok(CatalogSnapshot {
        entries,
        short_names,
    })
}
