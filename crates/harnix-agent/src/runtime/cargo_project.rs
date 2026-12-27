//! 从工作区清单读取包名、路径和依赖。查询项目和判断验证范围共用这份信息。
use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
use toml::Value;

#[derive(Default)]
pub(super) struct CargoProject {
    pub packages: Vec<Package>,
    pub default_members: Option<Vec<String>>,
}

pub(super) struct Package {
    pub name: String,
    pub rel_dir: String,
    pub entries: Vec<String>,
    pub local_deps: Vec<String>,
    pub tests: Vec<String>,
}

impl Package {
    pub fn test_command(&self) -> String {
        let target = if self.entries.iter().any(|e| e == "src/lib.rs") {
            " --lib"
        } else {
            ""
        };
        format!("cargo test --offline -p {}{target}", self.name)
    }
}

fn manifest(dir: &Path) -> Option<Value> {
    let file = dir.join("Cargo.toml");
    let meta = fs::symlink_metadata(&file).ok()?;
    if !meta.is_file() || meta.len() > 1024 * 1024 {
        return None;
    }
    fs::read_to_string(file).ok()?.parse().ok()
}

// 只展开工作区内的普通目录，不跟随仓库中的符号链接。
fn member_dirs(root: &Path, list: Option<&Value>) -> BTreeSet<PathBuf> {
    let mut result = BTreeSet::new();
    for entry in list
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let mut paths = vec![root.to_owned()];
        for part in Path::new(entry).components() {
            if part == Component::CurDir {
                continue;
            }
            let Component::Normal(name) = part else {
                paths.clear();
                break;
            };
            let mut next = vec![];
            for path in paths {
                if name == "*" {
                    for e in fs::read_dir(path).into_iter().flatten().flatten() {
                        if e.file_type().is_ok_and(|ft| ft.is_dir()) {
                            next.push(e.path());
                        }
                    }
                } else {
                    let dir = path.join(name);
                    if fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
                        next.push(dir);
                    }
                }
            }
            paths = next;
        }
        result.extend(paths);
    }
    result
}

impl CargoProject {
    pub fn load(root: &Path) -> Self {
        let Some(top) = manifest(root) else {
            return Self::default();
        };
        let workspace = top.get("workspace");
        let mut dirs = member_dirs(root, workspace.and_then(|w| w.get("members")));
        for skip in member_dirs(root, workspace.and_then(|w| w.get("exclude"))) {
            dirs.remove(&skip);
        }
        if top.get("package").is_some() {
            dirs.insert(root.to_owned());
        }
        let defaults = workspace
            .and_then(|w| w.get("default-members"))
            .map(|list| member_dirs(root, Some(list)))
            .or_else(|| {
                top.get("package")
                    .map(|_| BTreeSet::from([root.to_owned()]))
            });
        let mut project = Self {
            packages: vec![],
            default_members: defaults.as_ref().map(|_| vec![]),
        };
        for dir in dirs {
            let Some(doc) = manifest(&dir) else {
                continue;
            };
            let Some(name) = doc
                .get("package")
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
            {
                continue;
            }
            if let Some(names) = &mut project.default_members
                && defaults.as_ref().is_some_and(|set| set.contains(&dir))
            {
                names.push(name.to_string());
            }
            let mut deps = BTreeSet::new();
            let targets = doc
                .get("target")
                .and_then(Value::as_table)
                .into_iter()
                .flat_map(|t| t.values());
            for section in std::iter::once(&doc).chain(targets) {
                for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
                    let Some(table) = section.get(key).and_then(Value::as_table) else {
                        continue;
                    };
                    for (alias, spec) in table {
                        let actual = if spec.get("workspace").and_then(Value::as_bool) == Some(true)
                        {
                            workspace
                                .and_then(|w| w.get("dependencies"))
                                .and_then(|d| d.get(alias))
                                .unwrap_or(spec)
                        } else {
                            spec
                        };
                        if actual.get("path").is_some() {
                            deps.insert(
                                actual
                                    .get("package")
                                    .and_then(Value::as_str)
                                    .unwrap_or(alias)
                                    .to_owned(),
                            );
                        }
                    }
                }
            }
            let entries = ["src/lib.rs", "src/main.rs"]
                .into_iter()
                .filter(|e| dir.join(e).is_file())
                .map(String::from)
                .collect();
            let mut tests = vec![];
            let test_dir = dir.join("tests");
            if fs::symlink_metadata(&test_dir).is_ok_and(|m| m.is_dir()) {
                for entry in fs::read_dir(test_dir).into_iter().flatten().flatten() {
                    let path = entry.path();
                    if path.extension().is_some_and(|ext| ext == "rs")
                        && let Some(stem) = path.file_stem().and_then(|n| n.to_str())
                    {
                        tests.push(stem.to_owned());
                    }
                }
            }
            tests.sort();
            project.packages.push(Package {
                name: name.to_owned(),
                rel_dir: dir
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/"),
                entries,
                local_deps: deps.into_iter().collect(),
                tests,
            });
        }
        project
    }

    pub fn owner(&self, path: &Path) -> Option<&Package> {
        self.packages
            .iter()
            .filter(|pkg| path.starts_with(&pkg.rel_dir))
            .max_by_key(|pkg| pkg.rel_dir.len())
    }

    pub fn dependents(&self, name: &str) -> Vec<String> {
        let mut seen = BTreeSet::from([name]);
        let mut queue = VecDeque::from([name]);
        let mut result = vec![];
        while let Some(dep) = queue.pop_front() {
            for pkg in &self.packages {
                if pkg.local_deps.iter().any(|d| d == dep) && seen.insert(&pkg.name) {
                    queue.push_back(&pkg.name);
                    result.push(pkg.name.clone());
                }
            }
        }
        result
    }
}
