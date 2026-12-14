//! M-1a 第 6 节：opencode-search 解耦与适配层封装验证。
//!
//! 全部摘录自 `anomalyco/opencode-rune`（MIT，commit `2f3114d433a17e55a5221431f8d2b3cc1d746713`）的
//! 11 个内部算法模块保持私有且零业务修改，仅在本文件暴露 Harnix 自有类型与适配方法。

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports)]

use std::ops::Range;

mod arena;
mod file_rank;
mod fold;
mod fulltext;
mod fuzzysort;
mod model_search;
mod packed_paths;
mod path_index;
mod query;
mod slab;
mod tokenizer;

pub(crate) const MAX_PACKED_BYTES: usize = if (isize::MAX as u64) < (u32::MAX as u64) {
    isize::MAX as usize
} else {
    u32::MAX as usize
};

#[inline]
pub(crate) fn checked_packed_end(current: usize, add: usize) -> Option<u32> {
    let next = current.checked_add(add)?;
    (next <= MAX_PACKED_BYTES).then_some(next as u32)
}

pub(crate) use arena::{SUBSTRING, SearchArena};
pub(crate) use fold::{Folded, SearchFold};
pub(crate) use slab::{SlabFind, SlabMatch};

/// 文档内行级匹配结果（Harnix 自有公共类型）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentMatch {
    pub line: usize,
    pub byte_range: Range<usize>,
}

/// 文档内快速查找器（封装底层 `SlabFind`）。
#[derive(Default)]
pub struct DocumentFinder {
    inner: SlabFind,
}

impl DocumentFinder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_line(&mut self, line: &str) {
        self.inner.push(line);
    }

    pub fn find(&self, query: &str) -> Vec<DocumentMatch> {
        let mut out = Vec::new();
        self.inner.find(query, |m: SlabMatch| {
            out.push(DocumentMatch {
                line: m.row,
                byte_range: m.bytes,
            });
        });
        out
    }
}

/// 工作区路径模糊索引（封装底层 `PathIndex`）。
pub struct WorkspacePathFinder {
    inner: path_index::PathIndex,
}

impl WorkspacePathFinder {
    pub fn from_paths<I>(paths: I) -> Self
    where
        I: IntoIterator<Item = String>,
    {
        Self {
            inner: path_index::PathIndex::new(paths.into_iter()),
        }
    }

    pub fn len(&self) -> usize {
        self.inner.len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<String> {
        self.inner.query(query, limit)
    }
}

/// 列表/命令面板模糊匹配器（封装底层 `fuzzysort`）。
pub fn fuzzy_filter_items(query: &str, items: &[&str]) -> Vec<usize> {
    let targets: Vec<Vec<fuzzysort::Target>> = items
        .iter()
        .map(|s| vec![fuzzysort::Target::new(s)])
        .collect();
    let refs: Vec<&[fuzzysort::Target]> = targets.iter().map(Vec::as_slice).collect();
    fuzzysort::go(query, &refs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_finder_handles_ascii_and_cjk_with_accents() {
        let mut finder = DocumentFinder::new();
        finder.push_line("fn main() { println!(\"hello\"); }");
        finder.push_line("// 中文检索测试：Café résumé");

        let m1 = finder.find("HELLO");
        assert_eq!(m1, vec![DocumentMatch { line: 0, byte_range: 22..27 }]);

        let m2 = finder.find("cafe");
        assert_eq!(m2.len(), 1);
        assert_eq!(m2[0].line, 1);

        let m3 = finder.find("检索");
        assert_eq!(m3.len(), 1);
        assert_eq!(m3[0].line, 1);
    }

    #[test]
    fn workspace_path_finder_and_fuzzy_command_palette() {
        let idx = WorkspacePathFinder::from_paths(vec![
            "crates/harnix-core/src/lib.rs".to_owned(),
            "docs/requirements/agent.md".to_owned(),
            "experiments/m1a/track12/src/main.rs".to_owned(),
        ]);
        assert_eq!(idx.len(), 3);
        let hits = idx.search("hlib", 5);
        assert_eq!(hits.first().map(String::as_str), Some("crates/harnix-core/src/lib.rs"));

        let cmds = ["Open File", "Toggle Sidebar", "Agent: Review Diff"];
        let ranked = fuzzy_filter_items("ard", &cmds);
        assert_eq!(ranked.first().copied(), Some(2));
    }
}
