//! 工作区级插件实例与贡献目录作用域：锁外校验、提交核验、取消与回滚。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use harnix_agent::{ParsedEntry, parse_entries};
use harnix_plugin::{
    CatalogSnapshot, Contribution, ContributionKind, Event, ExecutionSide, Instance, InstanceRef,
    PackageRef, State, build_catalog, resolve, transition,
};
use harnix_protocol::{
    MAX_FRAME_BYTES, PluginCatalogEntryProto, PluginCatalogResp, PluginHighlightQueryProto,
    PluginInstance, PluginKeybindingProto, PluginPackageStatusProto, PluginThemeOverlayProto,
    encode_frame,
};

use super::PluginError;
use super::store::{
    EnabledPackageRef, Store, WorkspaceEnabledRecord, format_source_label, random_hex_8,
};
use super::verify::VerifiedPackage;

/// 工作区不可变插件目录快照（只含已校验元数据与内存只读资源，不含宿主路径）。
#[derive(Debug, Clone)]
pub struct WorkspaceCatalog {
    pub workspace_root: PathBuf,
    pub revision: u64,
    pub snapshot: CatalogSnapshot,
    pub entries: Vec<PluginCatalogEntryProto>,
    pub packages: Vec<PluginPackageStatusProto>,
    pub keybindings: Vec<PluginKeybindingProto>,
    pub instances: BTreeMap<String, Instance>,
    pub resources: BTreeMap<String, VerifiedPackage>,
    pub parsed_entries: BTreeMap<String, Vec<ParsedEntry>>,
}

impl WorkspaceCatalog {
    pub fn empty(workspace_root: PathBuf) -> Self {
        Self {
            workspace_root,
            revision: 0,
            snapshot: CatalogSnapshot::default(),
            entries: Vec::new(),
            packages: Vec::new(),
            keybindings: Vec::new(),
            instances: BTreeMap::new(),
            resources: BTreeMap::new(),
            parsed_entries: BTreeMap::new(),
        }
    }

    /// 列出当前工作区所有处于活跃/已加载状态的插件 ID（确定顺序）。
    pub fn enabled_ids(&self) -> Vec<String> {
        self.instances
            .iter()
            .filter(|(_, inst)| matches!(inst.state, State::Loaded | State::Active))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// 转换为协议 `PluginCatalogResp`（若版本未变则 `unchanged = true`）。
    pub fn to_proto(&self, known_revision: Option<u64>) -> PluginCatalogResp {
        if known_revision == Some(self.revision) {
            return PluginCatalogResp {
                revision: self.revision,
                unchanged: true,
                entries: Vec::new(),
                packages: Vec::new(),
                keybindings: Vec::new(),
            };
        }
        PluginCatalogResp {
            revision: self.revision,
            unchanged: false,
            entries: self.entries.clone(),
            packages: self.packages.clone(),
            keybindings: self.keybindings.clone(),
        }
    }

    /// 发布前核对目录编码大小是否超出协议帧上限 `MAX_FRAME_BYTES`。
    pub fn check_frame_size(&self) -> Result<(), PluginError> {
        let resp = self.to_proto(None);
        let mut buf = Vec::new();
        encode_frame(&resp, &mut buf).map_err(|err| {
            PluginError::new(
                "CATALOG_TOO_LARGE",
                format!("插件目录超过协议单帧上限（{MAX_FRAME_BYTES} 字节）: {err}"),
            )
        })
    }
}

/// 单个工作区作用域的可变状态。
struct ScopeState {
    uses: BTreeMap<String, usize>,
    revision: u64,
    next_generation: u64,
    catalog: Arc<WorkspaceCatalog>,
    disabling: BTreeSet<String>,
    cancel_tokens: BTreeMap<String, Arc<AtomicBool>>,
}

impl ScopeState {
    fn publish(&mut self, catalog: WorkspaceCatalog) {
        let live: BTreeSet<_> = catalog
            .instances
            .values()
            .filter(|i| matches!(i.state, State::Loaded | State::Active))
            .map(|i| i.reference.instance_id.clone())
            .collect();
        self.cancel_tokens.retain(|id, token| {
            let keep = live.contains(id);
            if !keep {
                token.store(true, Ordering::Release);
            }
            keep
        });
        for id in live {
            self.cancel_tokens.entry(id).or_default();
        }
        self.revision = catalog.revision;
        self.next_generation = self.next_generation.max(catalog.revision);
        self.catalog = Arc::new(catalog);
    }
}

/// 管理所有工作区的 `PluginScope` 集合。
pub struct ScopeManager {
    store: Arc<Store>,
    scopes: RwLock<BTreeMap<PathBuf, Arc<Mutex<ScopeState>>>>,
}

impl ScopeManager {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            scopes: RwLock::new(BTreeMap::new()),
        }
    }

    /// 获取或按磁盘状态首次恢复指定工作区的当前不可变快照。
    pub fn snapshot(&self, root: &Path) -> Arc<WorkspaceCatalog> {
        let canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let scope = self.get_or_init_scope(&canon);
        let guard = scope.lock().unwrap();
        Arc::clone(&guard.catalog)
    }

    /// 判断某个插件当前是否正在停用（停用时先挡住新请求）。
    pub fn is_disabling(&self, root: &Path, plugin_id: &str) -> bool {
        let canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let map = self.scopes.read().unwrap();
        let Some(scope) = map.get(&canon) else {
            return false;
        };
        scope.lock().unwrap().disabling.contains(plugin_id)
    }

    /// 获取某个实例 ID 的取消标记（供在途或排队调用检查）。
    pub fn cancel_token(&self, root: &Path, instance_id: &str) -> Option<Arc<AtomicBool>> {
        let canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let map = self.scopes.read().unwrap();
        let scope = map.get(&canon)?;
        scope
            .lock()
            .unwrap()
            .cancel_tokens
            .get(instance_id)
            .cloned()
    }

    /// 在指定工作区启用一个已安装的插件包（锁外验证候选，提交前核对版本与控制权代次）。
    pub fn enable_installed(
        &self,
        canon_root: &Path,
        plugin_id: &str,
        expected_revision: Option<u64>,
        expected_control_gen: u64,
        current_control_gen: &dyn Fn(&Path) -> u64,
    ) -> Result<u64, PluginError> {
        let lock = self.store.workspace_lock(canon_root)?;
        if !lock.plugins.contains_key(plugin_id)
            && self
                .store
                .read_ledger()?
                .records
                .values()
                .filter(|r| r.package.id == plugin_id)
                .count()
                > 1
        {
            return Err(PluginError::new(
                "AMBIGUOUS_RECORD",
                "存在多个安装版本，请升级客户端并明确选择版本",
            ));
        }
        let lock_entry = lock.plugins.get(plugin_id).ok_or_else(|| {
            PluginError::new(
                "PLUGIN_NOT_INSTALLED",
                format!("插件 `{plugin_id}` 尚未安装"),
            )
        })?;

        if lock_entry.source.kind == "link" {
            return Err(PluginError::new("DEV_DISABLED", "请使用开发链接入口"));
        }
        let verified_target = self.store.verify_entry(plugin_id, lock_entry, None)?;
        ensure_runtime_supported(&verified_target, self.store.runtimes)?;

        let scope = self.get_or_init_scope(canon_root);
        let (base_rev, next_gen, mut next_enabled, existing_instances) = {
            let guard = scope.lock().unwrap();
            if let Some(exp) = expected_revision
                && guard.revision != exp
            {
                return Err(PluginError::new(
                    "REVISION_CONFLICT",
                    format!("目录版本已变化（期望 {exp}，当前 {}）", guard.revision),
                ));
            }
            if guard.disabling.contains(plugin_id) {
                return Err(PluginError::new(
                    "PLUGIN_DISABLING",
                    format!("插件 `{plugin_id}` 正在停用，请稍后重试"),
                ));
            }
            let enabled_rec = self.store.read_workspace_enabled(canon_root)?;
            (
                guard.revision,
                guard.next_generation + 1,
                enabled_rec,
                guard.catalog.instances.clone(),
            )
        };

        // 锁外构造并校验候选目录（含依赖解析与单帧大小检查）
        next_enabled.enabled.insert(
            plugin_id.to_string(),
            EnabledPackageRef {
                record_key: None,
                approved: 0,
                plugin_id: plugin_id.to_string(),
                version: lock_entry.version.clone(),
                content_sha256: lock_entry.content_sha256.clone(),
                source_kind: lock_entry.source.kind.clone(),
                source_path: lock_entry.source.path.clone(),
            },
        );

        let (candidate, _) = build_workspace_catalog(
            &self.store,
            canon_root,
            base_rev + 1,
            &lock,
            &next_enabled,
            &existing_instances,
            Some((plugin_id, next_gen)),
        )?;
        candidate.check_frame_size()?;

        // 提交前再次核对版本和控制权代次
        let mut guard = scope.lock().unwrap();
        if guard.revision != base_rev {
            return Err(PluginError::new(
                "REVISION_CONFLICT",
                "工作区目录在提交期间被并发修改",
            ));
        }
        if current_control_gen(canon_root) != expected_control_gen {
            return Err(PluginError::new(
                "CONTROL_HANDOVER",
                "工作区控制权已发生交接，拒绝提交启用",
            ));
        }

        // 先落盘启用记录，失败保留旧快照
        self.store
            .write_workspace_enabled(canon_root, &next_enabled)?;

        guard.next_generation = next_gen;
        guard.publish(candidate);
        Ok(guard.revision)
    }

    /// 停用指定工作区中的插件：先挡住新请求，落盘后使旧实例失效并取消排队调用。
    pub fn disable_installed(
        &self,
        canon_root: &Path,
        plugin_id: &str,
        expected_revision: Option<u64>,
        expected_control_gen: u64,
        current_control_gen: &dyn Fn(&Path) -> u64,
    ) -> Result<u64, PluginError> {
        let scope = self.get_or_init_scope(canon_root);

        let (base_rev, old_instance, mut next_enabled, existing_instances) = {
            let mut guard = scope.lock().unwrap();
            if let Some(exp) = expected_revision
                && guard.revision != exp
            {
                return Err(PluginError::new(
                    "REVISION_CONFLICT",
                    format!("目录版本已变化（期望 {exp}，当前 {}）", guard.revision),
                ));
            }
            let Some(inst) = guard.catalog.instances.get(plugin_id).cloned() else {
                return Err(PluginError::new(
                    "PLUGIN_NOT_ENABLED",
                    format!("插件 `{plugin_id}` 未在当前工作区启用"),
                ));
            };
            if inst.state == State::Installed {
                return Err(PluginError::new(
                    "PLUGIN_NOT_ENABLED",
                    format!("插件 `{plugin_id}` 已处于停用状态"),
                ));
            }
            if guard.uses.contains_key(plugin_id) || guard.disabling.contains(plugin_id) {
                return Err(PluginError::new("SWITCH_BUSY", "插件仍在使用"));
            }
            // 先挡住新请求
            guard.disabling.insert(plugin_id.to_string());
            let enabled_rec = match self.store.read_workspace_enabled(canon_root) {
                Ok(r) => r,
                Err(e) => {
                    guard.disabling.remove(plugin_id);
                    return Err(e);
                }
            };
            (
                guard.revision,
                inst,
                enabled_rec,
                guard.catalog.instances.clone(),
            )
        };

        // 走 P0 状态机校验停用合法性
        let _disabled_inst = match transition(
            &old_instance,
            Event::Disable(old_instance.reference.clone()),
        ) {
            Ok(i) => i,
            Err(e) => {
                scope.lock().unwrap().disabling.remove(plugin_id);
                return Err(PluginError::new(e.code, e.message));
            }
        };

        next_enabled.enabled.remove(plugin_id);
        let lock = match self.store.workspace_lock(canon_root) {
            Ok(l) => l,
            Err(e) => {
                scope.lock().unwrap().disabling.remove(plugin_id);
                return Err(e);
            }
        };

        let candidate = match build_workspace_catalog(
            &self.store,
            canon_root,
            base_rev + 1,
            &lock,
            &next_enabled,
            &existing_instances,
            None,
        ) {
            Ok((c, _)) => c,
            Err(e) => {
                scope.lock().unwrap().disabling.remove(plugin_id);
                return Err(e);
            }
        };

        let mut guard = scope.lock().unwrap();
        if guard.revision != base_rev || current_control_gen(canon_root) != expected_control_gen {
            guard.disabling.remove(plugin_id);
            return Err(PluginError::new(
                "CONTROL_HANDOVER",
                "停用期间工作区版本或控制权发生变化",
            ));
        }

        if let Err(err) = self
            .store
            .write_workspace_enabled(canon_root, &next_enabled)
        {
            // 落盘失败：仅保留仍可信的旧实例，解除停用拦截
            guard.disabling.remove(plugin_id);
            return Err(err);
        }

        // 持久化成功：立刻取消旧实例排队调用、撤下条目并发布新快照
        guard.disabling.remove(plugin_id);
        guard.publish(candidate);
        Ok(guard.revision)
    }

    /// 同步共享安装记录。已有实例和各工作区的启用选择保持不变。
    pub(super) fn note_installed(
        &self,
        status: PluginPackageStatusProto,
        preserve: Option<&Path>,
    ) -> Vec<(PathBuf, u64)> {
        let mut updates = Vec::new();
        for (root, scope) in self.scopes.read().unwrap().iter() {
            let mut state = scope.lock().unwrap();
            if state
                .catalog
                .packages
                .iter()
                .any(|p| p.plugin_id == status.plugin_id)
            {
                continue;
            }
            // 启用失败保留旧贡献版本，发起窗口根据安装结果重新拉取管理列表。
            if Some(root.as_path()) != preserve {
                state.revision += 1;
                updates.push((root.clone(), state.revision));
            }
            let revision = state.revision;
            let catalog = Arc::make_mut(&mut state.catalog);
            catalog.revision = revision;
            catalog.packages.push(status.clone());
            catalog
                .packages
                .sort_by(|a, b| a.plugin_id.cmp(&b.plugin_id));
        }
        updates
    }

    fn get_or_init_scope(&self, canon_root: &Path) -> Arc<Mutex<ScopeState>> {
        {
            let map = self.scopes.read().unwrap();
            if let Some(existing) = map.get(canon_root) {
                return Arc::clone(existing);
            }
        }

        // 锁外从磁盘恢复（每次重启生成全新 instance_id）
        let initial_state = recover_scope_state(&self.store, canon_root);
        let mut map = self.scopes.write().unwrap();
        Arc::clone(
            map.entry(canon_root.to_path_buf())
                .or_insert_with(|| Arc::new(Mutex::new(initial_state))),
        )
    }
}

fn recover_scope_state(store: &Store, canon_root: &Path) -> ScopeState {
    if store.is_lock_corrupt() {
        return ScopeState {
            revision: 0,
            next_generation: 0,
            catalog: Arc::new(WorkspaceCatalog::empty(canon_root.to_path_buf())),
            uses: BTreeMap::new(),
            disabling: BTreeSet::new(),
            cancel_tokens: BTreeMap::new(),
        };
    }

    let Ok(lock) = store.workspace_lock(canon_root) else {
        return ScopeState {
            revision: 0,
            next_generation: 0,
            catalog: Arc::new(WorkspaceCatalog::empty(canon_root.to_path_buf())),
            uses: BTreeMap::new(),
            disabling: BTreeSet::new(),
            cancel_tokens: BTreeMap::new(),
        };
    };
    let Ok(enabled) = store.read_workspace_enabled(canon_root) else {
        return ScopeState {
            revision: 0,
            next_generation: 0,
            catalog: Arc::new(WorkspaceCatalog::empty(canon_root.to_path_buf())),
            uses: BTreeMap::new(),
            disabling: BTreeSet::new(),
            cancel_tokens: BTreeMap::new(),
        };
    };

    let (catalog, _) = match build_workspace_catalog(
        store,
        canon_root,
        store
            .current(canon_root)
            .ok()
            .flatten()
            .map_or(0, |b| b.revision),
        &lock,
        &enabled,
        &BTreeMap::new(),
        None,
    ) {
        Ok(pair) => pair,
        Err(_) => (WorkspaceCatalog::empty(canon_root.to_path_buf()), None),
    };

    let mut cancel_tokens = BTreeMap::new();
    for inst in catalog.instances.values() {
        if matches!(inst.state, State::Loaded | State::Active) {
            cancel_tokens.insert(
                inst.reference.instance_id.clone(),
                Arc::new(AtomicBool::new(false)),
            );
        }
    }

    ScopeState {
        revision: catalog.revision,
        next_generation: catalog.revision.max(1),
        catalog: Arc::new(catalog),
        uses: BTreeMap::new(),
        disabling: BTreeSet::new(),
        cancel_tokens,
    }
}

fn build_workspace_catalog(
    store: &Store,
    canon_root: &Path,
    revision: u64,
    lock: &harnix_plugin::PluginLock,
    enabled: &WorkspaceEnabledRecord,
    existing_instances: &BTreeMap<String, Instance>,
    activating: Option<(&str, u64)>,
) -> Result<(WorkspaceCatalog, Option<String>), PluginError> {
    let ws_str = canon_root.display().to_string();
    let mut verified_map: BTreeMap<String, VerifiedPackage> = BTreeMap::new();
    let mut instances: BTreeMap<String, Instance> = BTreeMap::new();
    let mut packages: Vec<PluginPackageStatusProto> = Vec::new();
    let mut new_activating_instance_id = None;

    // 1. 核验所有在当前工作区启用的包；副本异常的单个包转入 Suspended 隔离
    for (plugin_id, sel) in &enabled.enabled {
        let source_label = format_source_label(&sel.source_kind, sel.source_path.as_deref());
        let lock_ok = lock
            .plugins
            .get(plugin_id)
            .is_some_and(|e| e.content_sha256 == sel.content_sha256 && e.version == sel.version);

        let verify_res = if lock_ok {
            store.verify_entry(plugin_id, &lock.plugins[plugin_id], Some(sel))
        } else {
            Err(PluginError::new(
                "LOCK_MISMATCH",
                "锁文件与工作区选中记录不一致",
            ))
        };

        match verify_res {
            Ok(pkg) => {
                // 决定实例身份：若本次正新启用该插件或首次恢复，则分配新 instance_id
                let inst_ref = if let Some((act_id, act_gen)) = activating
                    && act_id == plugin_id
                {
                    let fresh_id = format!("inst-{}", random_hex_8());
                    new_activating_instance_id = Some(fresh_id.clone());
                    InstanceRef {
                        workspace: ws_str.clone(),
                        plugin_id: plugin_id.clone(),
                        instance_id: fresh_id,
                        generation: act_gen,
                    }
                } else if let Some(prev) = existing_instances.get(plugin_id)
                    && matches!(prev.state, State::Loaded | State::Active)
                    && prev.package.content_sha256 == sel.content_sha256
                {
                    prev.reference.clone()
                } else {
                    InstanceRef {
                        workspace: ws_str.clone(),
                        plugin_id: plugin_id.clone(),
                        instance_id: format!("inst-{}", random_hex_8()),
                        generation: revision.max(1),
                    }
                };

                let base_inst = Instance {
                    reference: inst_ref.clone(),
                    package: PackageRef {
                        id: plugin_id.clone(),
                        version: sel.version.clone(),
                        content_sha256: sel.content_sha256.clone(),
                        source: pkg.package.package_ref.source.clone(),
                    },
                    state: State::Installed,
                    declarative_only: !pkg.package.manifest.has_executable_entries(),
                };
                let loaded_inst = transition(&base_inst, Event::Enable(inst_ref.clone()))
                    .map_err(|e| PluginError::new(e.code, e.message))?;

                instances.insert(plugin_id.clone(), loaded_inst);
                verified_map.insert(plugin_id.clone(), pkg);
            }
            Err(err) => {
                // 正在显式启用该插件时直接报错；恢复已有记录时将其隔离为 Suspended
                if activating.is_some_and(|(id, _)| id == plugin_id) {
                    return Err(err);
                }
                let susp_ref = InstanceRef {
                    workspace: ws_str.clone(),
                    plugin_id: plugin_id.clone(),
                    instance_id: format!("inst-susp-{}", random_hex_8()),
                    generation: 0,
                };
                let susp_inst = Instance {
                    reference: susp_ref.clone(),
                    package: PackageRef {
                        id: plugin_id.clone(),
                        version: sel.version.clone(),
                        content_sha256: sel.content_sha256.clone(),
                        source: source_label.clone(),
                    },
                    state: State::Suspended,
                    declarative_only: true,
                };
                instances.insert(plugin_id.clone(), susp_inst);
                packages.push(PluginPackageStatusProto {
                    plugin_id: plugin_id.clone(),
                    name: plugin_id.clone(),
                    version: sel.version.clone(),
                    content_sha256: sel.content_sha256.clone(),
                    source_label,
                    installed: lock.plugins.contains_key(plugin_id),
                    enabled: false,
                    state: "Suspended".to_string(),
                    error_message: err.message,
                    instance: Some(to_proto_instance(&susp_ref)),
                });
            }
        }
    }

    // 1.5 传递暂停依赖已暂停的包，保留无关健康插件
    loop {
        let mut to_suspend: Vec<(String, String)> = Vec::new();
        for (plugin_id, pkg) in &verified_map {
            for dep in &pkg.package.manifest.dependencies {
                if !verified_map.contains_key(&dep.id)
                    && instances
                        .get(&dep.id)
                        .is_some_and(|i| i.state == State::Suspended)
                {
                    to_suspend.push((plugin_id.clone(), dep.id.clone()));
                    break;
                }
            }
        }
        if to_suspend.is_empty() {
            break;
        }
        for (plugin_id, dep_id) in to_suspend {
            if activating.is_some_and(|(id, _)| id == plugin_id) {
                return Err(PluginError::new(
                    "PLUGIN_SUSPENDED",
                    format!("依赖 `{dep_id}` 已暂停"),
                ));
            }
            let Some(pkg) = verified_map.remove(&plugin_id) else {
                continue;
            };
            let sel = &enabled.enabled[&plugin_id];
            let source_label = format_source_label(&sel.source_kind, sel.source_path.as_deref());
            let susp_ref = InstanceRef {
                workspace: ws_str.clone(),
                plugin_id: plugin_id.clone(),
                instance_id: format!("inst-susp-{}", random_hex_8()),
                generation: 0,
            };
            let susp_inst = Instance {
                reference: susp_ref.clone(),
                package: PackageRef {
                    id: plugin_id.clone(),
                    version: pkg.package.manifest.version.clone(),
                    content_sha256: pkg.package.package_ref.content_sha256.clone(),
                    source: source_label.clone(),
                },
                state: State::Suspended,
                declarative_only: true,
            };
            instances.insert(plugin_id.clone(), susp_inst);
            packages.push(PluginPackageStatusProto {
                plugin_id: plugin_id.clone(),
                name: pkg.package.manifest.name.clone(),
                version: sel.version.clone(),
                content_sha256: sel.content_sha256.clone(),
                source_label,
                installed: lock.plugins.contains_key(&plugin_id),
                enabled: false,
                state: "Suspended".to_string(),
                error_message: format!("依赖 `{dep_id}` 已暂停"),
                instance: Some(to_proto_instance(&susp_ref)),
            });
        }
    }

    // 2. 依赖拓扑顺序校验（使用 P0 的 resolve）
    let pkgs: Vec<_> = verified_map.values().map(|v| v.package.clone()).collect();
    if !pkgs.is_empty() {
        let host_api = semver::Version::new(1, 0, 0);
        resolve(&pkgs, &host_api)
            .map_err(|e| PluginError::new("DEPENDENCY_CONFLICT", e.to_string()))?;
    }

    // 3. 构造贡献目录与安全元数据（发布前先用 parse_entries 解析全部已登记文件，拒绝非法/伪造资源）
    let mut contributions = Vec::new();
    let mut entry_meta: BTreeMap<(ContributionKind, String), ExtraEntryMeta> = BTreeMap::new();
    let mut keybindings = Vec::new();
    let mut parsed_entries: BTreeMap<String, Vec<ParsedEntry>> = BTreeMap::new();

    for (plugin_id, pkg) in &verified_map {
        let inst = &instances[plugin_id];
        let sel = &enabled.enabled[plugin_id];
        let source_label = format_source_label(&sel.source_kind, sel.source_path.as_deref());
        let parsed = parse_registered_agent_entries(pkg)?;
        parsed_entries.insert(plugin_id.clone(), parsed);
        extract_package_contributions(
            pkg,
            &inst.reference,
            &source_label,
            &mut contributions,
            &mut entry_meta,
            &mut keybindings,
        )?;
        packages.push(PluginPackageStatusProto {
            plugin_id: plugin_id.clone(),
            name: pkg.package.manifest.name.clone(),
            version: pkg.package.manifest.version.clone(),
            content_sha256: pkg.package.package_ref.content_sha256.clone(),
            source_label,
            installed: true,
            enabled: true,
            state: format!("{:?}", inst.state),
            error_message: String::new(),
            instance: Some(to_proto_instance(&inst.reference)),
        });
    }

    // 4. 补入已安装但未在当前工作区启用的包状态
    for (plugin_id, lock_entry) in &lock.plugins {
        if enabled.enabled.contains_key(plugin_id) {
            continue;
        }
        let source_label =
            format_source_label(&lock_entry.source.kind, lock_entry.source.path.as_deref());
        let name = store
            .verify_entry(plugin_id, lock_entry, None)
            .map(|p| p.package.manifest.name)
            .unwrap_or_else(|_| plugin_id.clone());
        packages.push(PluginPackageStatusProto {
            plugin_id: plugin_id.clone(),
            name,
            version: lock_entry.version.clone(),
            content_sha256: lock_entry.content_sha256.clone(),
            source_label,
            installed: true,
            enabled: false,
            state: "Installed".to_string(),
            error_message: String::new(),
            instance: None,
        });
    }
    packages.sort_by(|a, b| a.plugin_id.cmp(&b.plugin_id));

    let snapshot =
        build_catalog(&contributions).map_err(|c| PluginError::new(c.code, c.message))?;

    let entries = snapshot
        .entries
        .iter()
        .map(|e| {
            let extra = entry_meta
                .get(&(e.kind, e.full_name.clone()))
                .cloned()
                .unwrap_or_default();
            PluginCatalogEntryProto {
                full_name: e.full_name.clone(),
                kind: if extra.runtime_command {
                    "palette_command"
                } else {
                    kind_to_wire(e.kind)
                }
                .to_string(),
                local_name: e.local_name.clone(),
                title: e.title.clone(),
                source_label: e.source_label.clone(),
                instance: Some(to_proto_instance(&e.instance)),
                execution_side: match e.side {
                    ExecutionSide::Client => "client".to_string(),
                    ExecutionSide::Server => "server".to_string(),
                },
                description: extra.description,
                default_key: extra.default_key,
                theme_overlay: extra.theme_overlay,
                highlight_query: extra.highlight_query,
            }
        })
        .collect();

    Ok((
        WorkspaceCatalog {
            workspace_root: canon_root.to_path_buf(),
            revision,
            snapshot,
            entries,
            packages,
            keybindings,
            instances,
            resources: verified_map,
            parsed_entries,
        },
        new_activating_instance_id,
    ))
}

#[derive(Debug, Clone, Default)]
struct ExtraEntryMeta {
    runtime_command: bool,
    description: String,
    default_key: String,
    theme_overlay: Option<PluginThemeOverlayProto>,
    highlight_query: Option<PluginHighlightQueryProto>,
}

const MAX_PLUGIN_THEME_BYTES: usize = 16 * 1024;
const MAX_PLUGIN_HIGHLIGHT_BYTES: usize = 32 * 1024;

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginThemeFile {
    text: PluginThemeTextFile,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginThemeTextFile {
    accent: [u8; 4],
}

pub(crate) fn validate_declarations(pkg: &VerifiedPackage) -> Result<(), PluginError> {
    parse_registered_agent_entries(pkg)?;
    let instance = InstanceRef {
        plugin_id: pkg.package.package_ref.id.clone(),
        instance_id: "preview".into(),
        workspace: String::new(),
        generation: 0,
    };
    extract_package_contributions(
        pkg,
        &instance,
        "",
        &mut Vec::new(),
        &mut BTreeMap::new(),
        &mut Vec::new(),
    )
}
fn extract_package_contributions(
    pkg: &VerifiedPackage,
    instance: &InstanceRef,
    source_label: &str,
    out: &mut Vec<Contribution>,
    meta: &mut BTreeMap<(ContributionKind, String), ExtraEntryMeta>,
    keybindings: &mut Vec<PluginKeybindingProto>,
) -> Result<(), PluginError> {
    let manifest = &pkg.package.manifest;
    let plugin_id = &manifest.id;
    let c = &manifest.contributions;

    // 键位先建立本地名映射，供命令摘要附带默认键位
    let mut cmd_keys: BTreeMap<String, String> = BTreeMap::new();
    for kb in &c.keybindings {
        cmd_keys.insert(kb.command.clone(), kb.chord.clone());
        keybindings.push(PluginKeybindingProto {
            command: format!("{plugin_id}:{}", kb.command),
            chord: kb.chord.clone(),
            instance: Some(to_proto_instance(instance)),
            source_label: source_label.to_string(),
        });
    }

    // 运行时命令和文本命令共用全名和键位，只有前者可以直接执行。
    for cmd in &c.palette_commands {
        if let Some(key) = cmd.default_key.as_deref().filter(|k| !k.trim().is_empty())
            && !cmd_keys.contains_key(&cmd.id)
        {
            cmd_keys.insert(cmd.id.clone(), key.into());
            keybindings.push(PluginKeybindingProto {
                command: format!("{plugin_id}:{}", cmd.id),
                chord: key.into(),
                instance: Some(to_proto_instance(instance)),
                source_label: source_label.into(),
            });
        }
        if cmd.handler.is_none() {
            continue;
        }
        out.push(Contribution {
            plugin_id: plugin_id.clone(),
            kind: ContributionKind::Command,
            local_name: cmd.id.clone(),
            title: cmd.title.clone(),
            source_label: source_label.into(),
            side: ExecutionSide::Server,
            instance: instance.clone(),
        });
        meta.insert(
            (ContributionKind::Command, format!("{plugin_id}:{}", cmd.id)),
            ExtraEntryMeta {
                runtime_command: true,
                description: manifest.name.clone(),
                default_key: cmd_keys.get(&cmd.id).cloned().unwrap_or_default(),
                ..Default::default()
            },
        );
    }
    for dir in &c.commands {
        let prefix = dir.trim_end_matches('/');
        for rec in &pkg.files {
            let rel = &rec.fact.path;
            if let Some(rest) = rel.strip_prefix(&format!("{prefix}/"))
                && !rest.contains('/')
                && let Some(stem) = rest.strip_suffix(".md")
            {
                let full_name = format!("{plugin_id}:{stem}");
                let palette = c.palette_commands.iter().find(|c| c.id == stem);
                if palette.is_some_and(|c| c.handler.is_some()) {
                    return Err(PluginError::new(
                        "DUPLICATE_CONTRIBUTION",
                        format!("文本命令和运行时命令同名 {full_name}"),
                    ));
                }
                out.push(Contribution {
                    plugin_id: plugin_id.clone(),
                    kind: ContributionKind::Command,
                    local_name: stem.to_string(),
                    title: palette.map_or_else(|| format!("/{full_name}"), |c| c.title.clone()),
                    source_label: source_label.to_string(),
                    side: ExecutionSide::Server,
                    instance: instance.clone(),
                });
                meta.insert(
                    (ContributionKind::Command, full_name),
                    ExtraEntryMeta {
                        description: format!("{} 命令", manifest.name),
                        default_key: cmd_keys.get(stem).cloned().unwrap_or_default(),
                        ..Default::default()
                    },
                );
            }
        }
    }

    // Skills（仅提取 frontmatter 摘要，绝不把正文放入目录）
    for dir in &c.skills {
        let prefix = dir.trim_end_matches('/');
        for rec in &pkg.files {
            let rel = &rec.fact.path;
            if let Some(rest) = rel.strip_prefix(&format!("{prefix}/"))
                && let Some(skill_name) = rest.strip_suffix("/SKILL.md")
                && !skill_name.contains('/')
            {
                let desc = extract_skill_description(&rec.bytes);
                let full_name = format!("{plugin_id}:{skill_name}");
                out.push(Contribution {
                    plugin_id: plugin_id.clone(),
                    kind: ContributionKind::Skill,
                    local_name: skill_name.to_string(),
                    title: skill_name.to_string(),
                    source_label: source_label.to_string(),
                    side: ExecutionSide::Server,
                    instance: instance.clone(),
                });
                meta.insert(
                    (ContributionKind::Skill, full_name),
                    ExtraEntryMeta {
                        description: desc,
                        ..Default::default()
                    },
                );
            }
        }
    }

    // Roles（只提取 name 和 title，绝不泄露 system_prompt）
    if let Some(roles_rel) = &c.roles
        && let Some(rec) = pkg.files.iter().find(|r| &r.fact.path == roles_rel)
        && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&rec.bytes)
        && let Some(arr) = val.as_array()
    {
        for item in arr {
            if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                let title = item
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or(name)
                    .to_string();
                let full_name = format!("{plugin_id}:{name}");
                out.push(Contribution {
                    plugin_id: plugin_id.clone(),
                    kind: ContributionKind::Role,
                    local_name: name.to_string(),
                    title: title.clone(),
                    source_label: source_label.to_string(),
                    side: ExecutionSide::Server,
                    instance: instance.clone(),
                });
                meta.insert(
                    (ContributionKind::Role, full_name),
                    ExtraEntryMeta {
                        description: title,
                        ..Default::default()
                    },
                );
            }
        }
    }

    // Subagents
    for dir in &c.agents {
        let prefix = dir.trim_end_matches('/');
        for rec in &pkg.files {
            let rel = &rec.fact.path;
            if let Some(rest) = rel.strip_prefix(&format!("{prefix}/"))
                && !rest.contains('/')
                && let Some(stem) = rest.strip_suffix(".md")
            {
                let full_name = format!("{plugin_id}:{stem}");
                out.push(Contribution {
                    plugin_id: plugin_id.clone(),
                    kind: ContributionKind::Agent,
                    local_name: stem.to_string(),
                    title: stem.to_string(),
                    source_label: source_label.to_string(),
                    side: ExecutionSide::Server,
                    instance: instance.clone(),
                });
                meta.insert(
                    (ContributionKind::Agent, full_name),
                    ExtraEntryMeta {
                        description: format!("{} 子代理", manifest.name),
                        ..Default::default()
                    },
                );
            }
        }
    }

    // Themes（仅下发经清单和大小核验的语义字段 text.accent RGBA u8，不传本机路径）
    for theme_rel in &c.themes {
        let rec = pkg
            .files
            .iter()
            .find(|r| &r.fact.path == theme_rel)
            .ok_or_else(|| {
                PluginError::new(
                    "INVALID_THEME",
                    format!("主题声明文件 `{theme_rel}` 不存在"),
                )
            })?;
        if rec.bytes.len() > MAX_PLUGIN_THEME_BYTES {
            return Err(PluginError::new(
                "INVALID_THEME",
                "主题声明超过 16 KiB 上限",
            ));
        }
        let parsed: PluginThemeFile = serde_json::from_slice(&rec.bytes).map_err(|e| {
            PluginError::new(
                "INVALID_THEME",
                format!("主题 `{theme_rel}` 仅允许覆盖语义字段 text.accent（RGBA u8 四通道）: {e}"),
            )
        })?;
        let stem = Path::new(theme_rel)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("theme")
            .to_ascii_lowercase();
        let full_name = format!("{plugin_id}:{stem}");
        out.push(Contribution {
            plugin_id: plugin_id.clone(),
            kind: ContributionKind::Theme,
            local_name: stem,
            title: format!("{} 配色", manifest.name),
            source_label: source_label.to_string(),
            side: ExecutionSide::Server,
            instance: instance.clone(),
        });
        meta.insert(
            (ContributionKind::Theme, full_name),
            ExtraEntryMeta {
                description: format!("{} 强调色", manifest.name),
                theme_overlay: Some(PluginThemeOverlayProto {
                    has_accent: true,
                    accent_r: u32::from(parsed.text.accent[0]),
                    accent_g: u32::from(parsed.text.accent[1]),
                    accent_b: u32::from(parsed.text.accent[2]),
                    accent_a: u32::from(parsed.text.accent[3]),
                }),
                ..Default::default()
            },
        );
    }

    // Highlights（仅允许 Rust/Go，经清单和大小核验后下发查询声明文本，不传本机路径）
    for (lang, query_rel) in &c.highlights {
        let lang_norm = lang.trim().to_ascii_lowercase();
        if !matches!(lang_norm.as_str(), "rust" | "go") {
            return Err(PluginError::new(
                "UNSUPPORTED_HIGHLIGHT_LANG",
                format!("插件高亮查询仅支持 rust/go，不支持 `{lang}`"),
            ));
        }
        let rec = pkg
            .files
            .iter()
            .find(|r| &r.fact.path == query_rel)
            .ok_or_else(|| {
                PluginError::new(
                    "INVALID_HIGHLIGHT",
                    format!("高亮查询声明文件 `{query_rel}` 不存在"),
                )
            })?;
        if rec.bytes.len() > MAX_PLUGIN_HIGHLIGHT_BYTES {
            return Err(PluginError::new(
                "INVALID_HIGHLIGHT",
                "高亮查询文件超过 32 KiB 上限",
            ));
        }
        let query_source = std::str::from_utf8(&rec.bytes)
            .map_err(|_| PluginError::new("INVALID_HIGHLIGHT", "高亮查询不是有效的 UTF-8 文本"))?
            .trim()
            .to_string();
        if query_source.is_empty() {
            return Err(PluginError::new(
                "INVALID_HIGHLIGHT",
                "高亮查询内容不能为空",
            ));
        }
        let lang = if lang_norm == "rust" {
            tree_sitter_rust::LANGUAGE
        } else {
            tree_sitter_go::LANGUAGE
        };
        tree_sitter::Query::new(&lang.into(), &query_source).map_err(|e| {
            PluginError::new(
                "INVALID_HIGHLIGHT",
                format!("无法编译高亮查询 {query_rel} {e}"),
            )
        })?;
        let full_name = format!("{plugin_id}:{lang_norm}");
        out.push(Contribution {
            plugin_id: plugin_id.clone(),
            kind: ContributionKind::Highlight,
            local_name: lang_norm.clone(),
            title: format!("{} ({lang_norm})", manifest.name),
            source_label: source_label.to_string(),
            side: ExecutionSide::Server,
            instance: instance.clone(),
        });
        meta.insert(
            (ContributionKind::Highlight, full_name),
            ExtraEntryMeta {
                description: format!("{lang_norm} 高亮查询"),
                highlight_query: Some(PluginHighlightQueryProto {
                    language: lang_norm,
                    query_source,
                }),
                ..Default::default()
            },
        );
    }

    Ok(())
}

/// 发布前仅收集清单登记的 Agent 贡献文件并交给 `harnix_agent::parse_entries` 解析校验。
fn parse_registered_agent_entries(pkg: &VerifiedPackage) -> Result<Vec<ParsedEntry>, PluginError> {
    let c = &pkg.package.manifest.contributions;
    let mut registered: Vec<(String, Vec<u8>)> = Vec::new();

    for rec in &pkg.files {
        let rel = &rec.fact.path;
        let is_cmd = c.commands.iter().any(|dir| {
            let prefix = dir.trim_end_matches('/');
            rel.strip_prefix(&format!("{prefix}/"))
                .is_some_and(|rest| !rest.contains('/') && rest.ends_with(".md"))
        });
        if is_cmd {
            let file_name = Path::new(rel)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            registered.push((format!("commands/{file_name}"), rec.bytes.clone()));
            continue;
        }

        let is_skill_file = c.skills.iter().any(|dir| {
            let prefix = dir.trim_end_matches('/');
            rel.strip_prefix(&format!("{prefix}/"))
                .is_some_and(|rest| rest.contains('/'))
        });
        if is_skill_file {
            for dir in &c.skills {
                let prefix = dir.trim_end_matches('/');
                if let Some(rest) = rel.strip_prefix(&format!("{prefix}/")) {
                    registered.push((format!("skills/{rest}"), rec.bytes.clone()));
                    break;
                }
            }
            continue;
        }

        if c.roles.as_deref() == Some(rel.as_str()) {
            registered.push(("roles.json".to_string(), rec.bytes.clone()));
            continue;
        }

        let is_agent = c.agents.iter().any(|dir| {
            let prefix = dir.trim_end_matches('/');
            rel.strip_prefix(&format!("{prefix}/"))
                .is_some_and(|rest| !rest.contains('/') && rest.ends_with(".md"))
        });
        if is_agent {
            let file_name = Path::new(rel)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            registered.push((format!("agents/{file_name}"), rec.bytes.clone()));
        }
    }

    parse_entries(&registered).map_err(|e| PluginError::new(e.code, e.message))
}

fn extract_skill_description(bytes: &[u8]) -> String {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return String::new();
    };
    let trimmed = text.trim_start();
    let Some(rest) = trimmed.strip_prefix("---") else {
        return String::new();
    };
    let Some(end) = rest.find("\n---") else {
        return String::new();
    };
    for line in rest[..end].lines() {
        if let Some(val) = line.trim().strip_prefix("description:") {
            return val.trim().trim_matches('"').trim_matches('\'').to_string();
        }
    }
    String::new()
}

fn ensure_runtime_supported(
    pkg: &VerifiedPackage,
    runtimes: super::RuntimeCapabilities,
) -> Result<(), PluginError> {
    super::ensure_manifest_runtime_supported(&pkg.package.manifest, runtimes)
}

pub(crate) fn to_proto_instance(inst: &InstanceRef) -> PluginInstance {
    PluginInstance {
        workspace: inst.workspace.clone(),
        plugin_id: inst.plugin_id.clone(),
        instance_id: inst.instance_id.clone(),
        generation: inst.generation,
    }
}

fn kind_to_wire(kind: ContributionKind) -> &'static str {
    match kind {
        ContributionKind::Command => "command",
        ContributionKind::Skill => "skill",
        ContributionKind::Role => "role",
        ContributionKind::Agent => "agent",
        ContributionKind::Theme => "theme",
        ContributionKind::Highlight => "highlight",
        ContributionKind::Tool => "tool",
        ContributionKind::View => "view",
    }
}

pub struct UseLease {
    scope: Arc<Mutex<ScopeState>>,
    id: String,
}
impl Drop for UseLease {
    fn drop(&mut self) {
        let mut s = self.scope.lock().unwrap();
        if let Some(n) = s.uses.get_mut(&self.id) {
            *n -= 1;
            if *n == 0 {
                s.uses.remove(&self.id);
            }
        }
    }
}
impl ScopeManager {
    pub fn begin_use(&self, root: &Path, id: &str) -> Result<UseLease, PluginError> {
        let scope = self.get_or_init_scope(root);
        {
            let mut state = scope.lock().unwrap();
            if state.disabling.contains(id) {
                return Err(PluginError::new("PLUGIN_STALE", "插件正在切换"));
            }
            *state.uses.entry(id.to_owned()).or_default() += 1;
        }
        Ok(UseLease {
            scope,
            id: id.to_owned(),
        })
    }
    pub(super) fn replace_batch(
        &self,
        ctx: &super::RequestContext,
        changed: &BTreeSet<String>,
        enabled: &WorkspaceEnabledRecord,
        lock: &harnix_plugin::PluginLock,
        commit: impl FnOnce() -> Result<(), PluginError>,
    ) -> Result<(), PluginError> {
        let root = &ctx.workspace_root;
        let scope = self.get_or_init_scope(root);
        let old = self.snapshot(root);
        if old.revision != ctx.catalog_revision {
            return Err(super::batch::stale());
        }
        let mut keep = old.instances.clone();
        keep.retain(|id, _| !changed.contains(id));
        let (candidate, _) = build_workspace_catalog(
            &self.store,
            root,
            old.revision + 1,
            lock,
            enabled,
            &keep,
            None,
        )?;
        if candidate
            .instances
            .iter()
            .any(|(id, i)| changed.contains(id) && i.state == State::Suspended)
        {
            return Err(PluginError::new("PLUGIN_SUSPENDED", "无法切换到已隔离版本"));
        }
        for pkg in candidate.resources.values() {
            ensure_runtime_supported(pkg, self.store.runtimes)?;
        }
        candidate.check_frame_size()?;
        {
            let mut s = scope.lock().unwrap();
            if s.revision != old.revision || !s.disabling.is_disjoint(changed) {
                return Err(super::batch::stale());
            }
            s.disabling.extend(changed.iter().cloned());
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
        while scope
            .lock()
            .unwrap()
            .uses
            .keys()
            .any(|id| changed.contains(id))
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut s = scope.lock().unwrap();
        s.disabling.retain(|id| !changed.contains(id));
        if s.uses.keys().any(|id| changed.contains(id)) {
            return Err(PluginError::new(
                "SWITCH_BUSY",
                "旧任务仍在执行，未切换版本",
            ));
        }
        if s.revision != old.revision {
            return Err(super::batch::stale());
        }
        commit()?;
        s.publish(candidate);
        Ok(())
    }
}

impl ScopeManager {
    pub(super) fn remove_installed_status(&self, id: &str, digest: &str) -> Vec<(PathBuf, u64)> {
        let mut changed = Vec::new();
        for (root, scope) in self.scopes.read().unwrap().iter() {
            let mut state = scope.lock().unwrap();
            let revision = state.revision + 1;
            let catalog = Arc::make_mut(&mut state.catalog);
            let count = catalog.packages.len();
            catalog
                .packages
                .retain(|p| p.enabled || p.plugin_id != id || p.content_sha256 != digest);
            if count != catalog.packages.len() {
                catalog.revision = revision;
                state.revision = revision;
                changed.push((root.clone(), revision));
            }
        }
        changed
    }
    pub(super) fn enforce_policy(&self) -> Result<Vec<(PathBuf, u64)>, PluginError> {
        let scopes = self.scopes.read().unwrap().clone();
        let mut changed = Vec::new();
        for (root, scope) in scopes {
            let mut state = scope.lock().unwrap();
            let batch = self.store.batch(&root)?;
            let ledger = self.store.read_ledger()?;
            let (enabled, lock) = batch.view(&ledger)?;
            let revoked = batch
                .selected
                .iter()
                .filter_map(|(id, key)| {
                    let r = &ledger.records[key];
                    self.store
                        .policy
                        .check(r, batch.approvals.get(id).copied().unwrap_or_default())
                        .err()
                        .map(|_| id.clone())
                })
                .collect::<BTreeSet<_>>();
            if revoked.is_empty() {
                continue;
            }
            let revision = state.revision + 1;
            let mut catalog = build_workspace_catalog(
                &self.store,
                &root,
                revision,
                &lock,
                &enabled,
                &state.catalog.instances,
                None,
            )
            .map(|v| v.0)
            .unwrap_or_else(|_| WorkspaceCatalog::empty(root.clone()));
            catalog.revision = revision;
            state.publish(catalog);
            changed.push((root, revision))
        }
        Ok(changed)
    }
}
#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use harnix_protocol::PluginApplyReq;

    use crate::plugins::{PluginHost, RequestContext};

    #[test]
    fn appearance_fixture_emits_verified_theme_and_highlight_declarations() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "harnix-appearance-scope-{}-{nanos}",
            std::process::id()
        ));
        let home = base.join("home");
        let ws = base.join("ws");
        fs::create_dir_all(&ws).unwrap();
        let canon = ws.canonicalize().unwrap();
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/plugins/acme.appearance");

        let host = PluginHost::open(&home).unwrap();
        let ctx = RequestContext {
            user_id: "alice".into(),
            client_id: 1,
            workspace_root: canon.clone(),
            catalog_revision: 0,
            control_generation: 0,
        };
        let preview = host.preview(&ctx, &fixture).unwrap();
        let applied = host
            .apply(
                &ctx,
                &PluginApplyReq {
                    workspace_root: canon.display().to_string(),
                    action: "install_enable".into(),
                    ticket: preview.ticket,
                    package: None,
                    expected_revision: Some(0),
                    request_id: "app-1".into(),
                    local_proof: String::new(),
                },
            )
            .unwrap();
        assert!(applied.enabled);

        let cat = host.catalog_proto(&canon, None);
        let theme = cat
            .entries
            .iter()
            .find(|e| e.kind == "theme")
            .expect("theme entry");
        let overlay = theme.theme_overlay.as_ref().expect("theme overlay");
        assert!(overlay.has_accent);
        assert_eq!(
            (
                overlay.accent_r,
                overlay.accent_g,
                overlay.accent_b,
                overlay.accent_a
            ),
            (245, 158, 11, 255)
        );

        let hl = cat
            .entries
            .iter()
            .find(|e| e.kind == "highlight")
            .expect("highlight entry");
        let query = hl.highlight_query.as_ref().expect("highlight query");
        assert_eq!(query.language, "rust");
        assert_eq!(query.query_source, "(identifier) @function");

        // 确认目录中不包含本机插件目录路径
        let serialized = format!("{cat:?}");
        assert!(!serialized.contains(&home.display().to_string()));
        assert!(!serialized.contains(&fixture.display().to_string()));

        let _ = crate::plugins::store::remove_dir_force(&base);
    }
}
