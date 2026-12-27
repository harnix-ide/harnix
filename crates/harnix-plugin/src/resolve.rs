//! 插件依赖解析、版本区间核对与可重复拓扑排序。

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::fmt;

use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};

use crate::manifest::Manifest;

/// 安装时由服务端核验的不可变包身份。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PackageRef {
    pub id: String,
    pub source: String,
    pub version: String,
    pub content_sha256: String,
}

/// 参与依赖解析的已核验插件包。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Package {
    pub manifest: Manifest,
    pub package_ref: PackageRef,
}

/// 按依赖在前、结果可重复排序的加载顺序。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadOrder {
    pub ids: Vec<String>,
}

/// 依赖解析失败原因。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolveError {
    IncompatibleHostApi {
        id: String,
        required: String,
        host: String,
    },
    SourceConflict {
        id: String,
        sources: Vec<String>,
    },
    DuplicatePackage {
        id: String,
    },
    MissingDependency {
        package: String,
        dependency: String,
    },
    VersionConflict {
        id: String,
        installed: String,
        required_by: Vec<String>,
    },
    Cycle(Vec<String>),
    InvalidVersion {
        id: String,
        value: String,
    },
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IncompatibleHostApi { id, required, host } => {
                write!(
                    f,
                    "插件 `{id}` 要求宿主 API `{required}`，当前宿主为 `{host}`"
                )
            }
            Self::SourceConflict { id, sources } => {
                write!(f, "插件 `{id}` 存在多个冲突来源: {}", sources.join(", "))
            }
            Self::DuplicatePackage { id } => write!(f, "重复提供插件 `{id}`"),
            Self::MissingDependency {
                package,
                dependency,
            } => write!(f, "插件 `{package}` 缺少依赖 `{dependency}`"),
            Self::VersionConflict {
                id,
                installed,
                required_by,
            } => write!(
                f,
                "插件 `{id}` 版本 `{installed}` 不满足依赖要求: {}",
                required_by.join("; ")
            ),
            Self::Cycle(chain) => write!(f, "检测到循环依赖: {}", chain.join(" -> ")),
            Self::InvalidVersion { id, value } => {
                write!(f, "插件 `{id}` 含非法语义化版本 `{value}`")
            }
        }
    }
}

impl std::error::Error for ResolveError {}

/// 解析插件集合的宿主 API 兼容性、来源唯一性、版本区间约束与可重复拓扑加载顺序（依赖在前）。
pub fn resolve(packages: &[Package], host_api: &Version) -> Result<LoadOrder, ResolveError> {
    let mut by_id: BTreeMap<String, &Package> = BTreeMap::new();
    for pkg in packages {
        let id = &pkg.manifest.id;
        if let Some(existing) = by_id.get(id) {
            if existing.package_ref.source != pkg.package_ref.source
                || existing.package_ref.version != pkg.package_ref.version
                || existing.package_ref.content_sha256 != pkg.package_ref.content_sha256
            {
                let mut sources = vec![
                    existing.package_ref.source.clone(),
                    pkg.package_ref.source.clone(),
                ];
                sources.sort();
                sources.dedup();
                return Err(ResolveError::SourceConflict {
                    id: id.clone(),
                    sources,
                });
            }
            return Err(ResolveError::DuplicatePackage { id: id.clone() });
        }
        by_id.insert(id.clone(), pkg);
    }

    // 1. 校验宿主 API 与各包自身语义化版本
    let mut parsed_versions: BTreeMap<String, Version> = BTreeMap::new();
    for (id, pkg) in &by_id {
        let api_req = VersionReq::parse(pkg.manifest.api_version.trim()).map_err(|_| {
            ResolveError::InvalidVersion {
                id: id.clone(),
                value: pkg.manifest.api_version.clone(),
            }
        })?;
        if !api_req.matches(host_api) {
            return Err(ResolveError::IncompatibleHostApi {
                id: id.clone(),
                required: pkg.manifest.api_version.clone(),
                host: host_api.to_string(),
            });
        }
        let ver = Version::parse(pkg.manifest.version.trim()).map_err(|_| {
            ResolveError::InvalidVersion {
                id: id.clone(),
                value: pkg.manifest.version.clone(),
            }
        })?;
        parsed_versions.insert(id.clone(), ver);
    }

    // 2. 校验依赖存在性与版本交集，建立 `dep -> dependents` 与入度表
    let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut deps_of: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut indegree: BTreeMap<String, usize> = BTreeMap::new();
    for id in by_id.keys() {
        dependents.insert(id.clone(), Vec::new());
        deps_of.insert(id.clone(), Vec::new());
        indegree.insert(id.clone(), 0);
    }

    let mut failed_reqs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, pkg) in &by_id {
        let mut sorted_deps: Vec<_> = pkg.manifest.dependencies.iter().collect();
        sorted_deps.sort_by(|a, b| a.id.cmp(&b.id));
        for dep in sorted_deps {
            let Some(dep_ver) = parsed_versions.get(&dep.id) else {
                return Err(ResolveError::MissingDependency {
                    package: id.clone(),
                    dependency: dep.id.clone(),
                });
            };
            let req = VersionReq::parse(dep.version.trim()).map_err(|_| {
                ResolveError::InvalidVersion {
                    id: id.clone(),
                    value: dep.version.clone(),
                }
            })?;
            if !req.matches(dep_ver) {
                failed_reqs
                    .entry(dep.id.clone())
                    .or_default()
                    .push(format!("{id} requires {}", dep.version));
            }
            dependents
                .entry(dep.id.clone())
                .or_default()
                .push(id.clone());
            deps_of.entry(id.clone()).or_default().push(dep.id.clone());
            *indegree.entry(id.clone()).or_insert(0) += 1;
        }
    }
    if let Some((dep_id, reqs)) = failed_reqs.into_iter().next() {
        return Err(ResolveError::VersionConflict {
            installed: parsed_versions[&dep_id].to_string(),
            id: dep_id,
            required_by: reqs,
        });
    }

    // 3. 确定性 Kahn 拓扑排序（最小字典序优先）
    let mut ready: BinaryHeap<Reverse<String>> = BinaryHeap::new();
    for (id, &deg) in &indegree {
        if deg == 0 {
            ready.push(Reverse(id.clone()));
        }
    }
    let mut order = Vec::with_capacity(by_id.len());
    while let Some(Reverse(curr)) = ready.pop() {
        order.push(curr.clone());
        if let Some(children) = dependents.get(&curr) {
            for next in children {
                if let Some(deg) = indegree.get_mut(next) {
                    *deg -= 1;
                    if *deg == 0 {
                        ready.push(Reverse(next.clone()));
                    }
                }
            }
        }
    }

    if order.len() == by_id.len() {
        return Ok(LoadOrder { ids: order });
    }

    // 4. 存在环：按字典序 DFS 找出完整、可重复的环路径（从最小节点起止）
    let cycle = find_deterministic_cycle(&deps_of);
    Err(ResolveError::Cycle(cycle))
}

fn find_deterministic_cycle(deps_of: &BTreeMap<String, Vec<String>>) -> Vec<String> {
    let mut state: BTreeMap<&str, u8> = BTreeMap::new(); // 0=unvisited, 1=visiting, 2=done
    let mut stack: Vec<&str> = Vec::new();

    fn dfs<'a>(
        node: &'a str,
        deps_of: &'a BTreeMap<String, Vec<String>>,
        state: &mut BTreeMap<&'a str, u8>,
        stack: &mut Vec<&'a str>,
    ) -> Option<Vec<String>> {
        state.insert(node, 1);
        stack.push(node);
        if let Some(neighbors) = deps_of.get(node) {
            let mut sorted: BTreeSet<&str> = BTreeSet::new();
            for n in neighbors {
                sorted.insert(n.as_str());
            }
            for next in sorted {
                match state.get(next).copied().unwrap_or(0) {
                    1 => {
                        let start = stack.iter().position(|&s| s == next).unwrap_or(0);
                        let mut ring: Vec<String> =
                            stack[start..].iter().map(|s| (*s).to_string()).collect();
                        // 旋转到字典序最小节点开头，保证任意输入顺序得到完全一致的环表示
                        if let Some((min_idx, _)) =
                            ring.iter().enumerate().min_by(|a, b| a.1.cmp(b.1))
                        {
                            ring.rotate_left(min_idx);
                        }
                        if let Some(first) = ring.first().cloned() {
                            ring.push(first);
                        }
                        return Some(ring);
                    }
                    0 => {
                        if let Some(found) = dfs(next, deps_of, state, stack) {
                            return Some(found);
                        }
                    }
                    _ => {}
                }
            }
        }
        stack.pop();
        state.insert(node, 2);
        None
    }

    for node in deps_of.keys() {
        if state.get(node.as_str()).copied().unwrap_or(0) == 0
            && let Some(found) = dfs(node.as_str(), deps_of, &mut state, &mut stack)
        {
            return found;
        }
    }
    Vec::new()
}
