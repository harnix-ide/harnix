//! 工作区目录树与惰性展开投影（FR-C5：忽略构建产物与 `.git/objects`）。

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const DEFAULT_IGNORED_NAMES: &[&str] = &["target", "node_modules", ".git", ".DS_Store"];

/// 供 UI 虚拟化或滚动列表消费的扁平树节点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub expanded: bool,
}

/// 惰性加载的本地工作区文件树。
#[derive(Debug)]
pub struct WorkspaceTree {
    root: PathBuf,
    expanded: HashSet<PathBuf>,
    rows: Vec<TreeRow>,
}

impl WorkspaceTree {
    pub fn open(root: PathBuf) -> io::Result<Self> {
        let mut tree = Self {
            root: root.clone(),
            expanded: HashSet::from([root]),
            rows: Vec::new(),
        };
        tree.rebuild()?;
        Ok(tree)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn visible_rows(&self) -> &[TreeRow] {
        &self.rows
    }

    pub fn toggle_dir(&mut self, path: &Path) -> io::Result<bool> {
        if self.expanded.contains(path) {
            self.expanded.remove(path);
        } else {
            self.expanded.insert(path.to_path_buf());
        }
        self.rebuild()?;
        Ok(self.expanded.contains(path))
    }

    /// 展开目标的所有父目录，让新建和移动后的文件可见。
    pub fn reveal(&mut self, path: &Path) -> io::Result<()> {
        for parent in path
            .ancestors()
            .skip(1)
            .take_while(|p| p.starts_with(&self.root))
        {
            self.expanded.insert(parent.to_path_buf());
        }
        self.rebuild()
    }

    pub fn rebuild(&mut self) -> io::Result<()> {
        self.rows.clear();
        let root_clone = self.root.clone();
        self.collect_children(&root_clone, 0)
    }

    fn collect_children(&mut self, dir: &Path, depth: usize) -> io::Result<()> {
        let mut dirs = Vec::new();
        let mut files = Vec::new();

        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy().into_owned();
            if DEFAULT_IGNORED_NAMES.contains(&name.as_str()) {
                continue;
            }
            let path = entry.path();
            let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
            if is_dir {
                dirs.push((name, path));
            } else {
                files.push((name, path));
            }
        }

        dirs.sort_by_key(|a| a.0.to_lowercase());
        files.sort_by_key(|a| a.0.to_lowercase());

        for (name, path) in dirs {
            let is_expanded = self.expanded.contains(&path);
            self.rows.push(TreeRow {
                path: path.clone(),
                name,
                depth,
                is_dir: true,
                expanded: is_expanded,
            });
            if is_expanded && depth < 12 {
                let _ = self.collect_children(&path, depth + 1);
            }
        }

        for (name, path) in files {
            self.rows.push(TreeRow {
                path,
                name,
                depth,
                is_dir: false,
                expanded: false,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn tree_skips_target_and_toggles_subdirectories() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() % 1_000_000)
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!("hx-tree-{}-{nanos}", std::process::id()));
        fs::create_dir_all(root.join("src")).expect("src");
        fs::create_dir_all(root.join("target/debug")).expect("target");
        fs::write(root.join("Cargo.toml"), "[package]").expect("cargo");
        fs::write(root.join("src/main.rs"), "fn main() {}").expect("main");

        let mut tree = WorkspaceTree::open(root.clone()).expect("open tree");
        assert!(tree.visible_rows().iter().all(|r| r.name != "target"));
        assert!(tree.visible_rows().iter().any(|r| r.name == "src"));
        assert!(!tree.visible_rows().iter().any(|r| r.name == "main.rs"));

        let expanded = tree.toggle_dir(&root.join("src")).expect("expand src");
        assert!(expanded);
        assert!(tree.visible_rows().iter().any(|r| r.name == "main.rs"));

        let _ = fs::remove_dir_all(&root);
    }
}
