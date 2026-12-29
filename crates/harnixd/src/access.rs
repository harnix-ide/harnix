//! 控制权跟随已鉴权的传输连接。路径按服务端文件系统归一化。
use harnix_protocol::{
    MuxStream, PluginCatalogChanged, PluginUiChanged, WorkspaceAccess, WorkspaceRequest,
    read_frame, write_frame,
};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::watch;

#[derive(Default)]
struct Lease {
    members: HashSet<u64>,
    writer: u64,
    inherited_from: Option<PathBuf>,
    pending: Option<(u64, u64)>,
    revision: u64,
}

#[derive(Default)]
struct Registry {
    live: HashSet<u64>,
    leases: BTreeMap<PathBuf, Lease>,
    watches: BTreeMap<(u64, PathBuf), usize>,
    control_generations: BTreeMap<PathBuf, u64>,
    plugin_revisions: BTreeMap<PathBuf, u64>,
    plugin_ui_revisions: BTreeMap<PathBuf, u64>,
    plugin_negotiated_conns: HashSet<u64>,
    next: u64,
    writes: BTreeMap<u64, (u64, PathBuf)>,
}

pub(crate) struct Access {
    registry: Mutex<Registry>,
    updated: watch::Sender<()>,
}

impl Default for Access {
    fn default() -> Self {
        Self {
            registry: Mutex::default(),
            updated: watch::channel(()).0,
        }
    }
}

const READ_ONLY: &str = "当前工作区只读，请先申请接管";
const BUSY: &str = "工作区正在写入，请稍后再交接";

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn root_path(root: &str) -> Result<PathBuf, String> {
    let path = Path::new(root)
        .canonicalize()
        .map_err(|e| format!("无法打开工作区。{e}"))?;
    if !path.is_dir() {
        return Err("工作区必须是目录".into());
    }
    Ok(path)
}

// 新文件还不存在时也要解析祖先目录的符号链接。
fn normalized(path: &Path) -> Result<PathBuf, String> {
    for ancestor in path.ancestors() {
        if let Ok(base) = ancestor.canonicalize() {
            let tail = path.strip_prefix(ancestor).map_err(|e| e.to_string())?;
            if tail
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
            {
                return Err("写入路径包含无效目录".into());
            }
            return Ok(base.join(tail));
        }
    }
    Err("无法确定写入路径".into())
}

impl Registry {
    fn join(&mut self, client: u64, root: &Path) -> Result<bool, String> {
        if !self.live.contains(&client) {
            return Err("连接已关闭".into());
        }
        if let Some(lease) = self.leases.get_mut(root) {
            return Ok(lease.members.insert(client));
        }
        let inherited = self
            .leases
            .iter()
            .filter(|(path, _)| root.starts_with(path))
            .max_by_key(|(path, _)| path.components().count())
            .map(|(parent, lease)| {
                (
                    lease.writer,
                    Some(lease.inherited_from.as_ref().unwrap_or(parent).clone()),
                )
            });
        // 上个窗口已经退出时，后台 Agent 可能仍在完成最后一次写入。
        let draining = self
            .writes
            .values()
            .any(|(who, path)| !self.live.contains(who) && overlaps(root, path));
        let (writer, inherited_from) =
            inherited.unwrap_or((if draining { 0 } else { client }, None));
        self.leases.insert(
            root.into(),
            Lease {
                members: HashSet::from([client]),
                writer,
                inherited_from,
                ..Default::default()
            },
        );
        Ok(true)
    }

    fn snapshot(&self, client: u64, root: &Path) -> Result<WorkspaceAccess, String> {
        let lease = self
            .leases
            .get(root)
            .filter(|l| l.members.contains(&client))
            .ok_or("请先打开工作区")?;
        let mut state = WorkspaceAccess {
            client_id: client,
            writer_id: lease.writer,
            canonical_root: root.display().to_string(),
            revision: lease.revision,
            ..Default::default()
        };
        for (path, child) in &self.leases {
            if !path.starts_with(root) {
                continue;
            }
            if path != root && child.writer != client {
                state.blocked_paths.push(path.display().to_string());
            }
            if state.ticket == 0
                && (path == root || child.writer == client)
                && let Some((requester, ticket)) = child.pending
            {
                state.ticket = ticket;
                state.requester_id = requester;
                state.requested_root = path.display().to_string();
            }
        }
        Ok(state)
    }

    fn snapshot_with_plugins(
        &self,
        client: u64,
        root: &Path,
        watch_plugins: bool,
    ) -> Result<WorkspaceAccess, String> {
        let mut state = self.snapshot(client, root)?;
        if watch_plugins && self.plugin_negotiated_conns.contains(&client) {
            if let Some(&plugin_rev) = self.plugin_revisions.get(root)
                && plugin_rev > 0
            {
                state.plugin_catalog_changed = Some(PluginCatalogChanged {
                    workspace_root: root.display().to_string(),
                    revision: plugin_rev,
                });
            }
            if let Some(&ui_rev) = self.plugin_ui_revisions.get(root)
                && ui_rev > 0
            {
                state.plugin_ui_changed = Some(PluginUiChanged {
                    workspace_root: root.display().to_string(),
                    revision: ui_rev,
                });
            }
        }
        Ok(state)
    }

    fn act(&mut self, client: u64, root: &Path, req: &WorkspaceRequest) -> Result<(), String> {
        let current = self.snapshot(client, root)?;
        let action = req.action.as_str();
        if action == "release" {
            if current.writer_id != client {
                return Err(READ_ONLY.into());
            }
            if current.ticket != 0 {
                return Err("请先处理待交接的申请".into());
            }
            if self.busy(root) {
                return Err(BUSY.into());
            }
            self.handover(root, 0);
            return Ok(());
        }
        if action == "request" {
            if current.writer_id == client {
                return Err("已经持有控制权".into());
            }
            if self.leases[root].pending.is_some() {
                return Err("已有待处理的接管申请".into());
            }
            if current.writer_id == 0 && self.busy(root) {
                return Err(BUSY.into());
            }
            self.next += 1;
            if current.writer_id == 0 {
                self.handover(root, client);
            } else {
                self.leases.get_mut(root).unwrap().pending = Some((client, self.next));
            }
            return Ok(());
        }
        if current.ticket == 0 || current.ticket != req.ticket {
            return Err("接管申请已失效".into());
        }
        let path = Path::new(&current.requested_root);
        if action == "accept" && self.busy(path) {
            return Err(BUSY.into());
        }
        let lease = &self.leases[path];
        match action {
            "accept" if lease.writer == client => self.handover(path, current.requester_id),
            "deny" if lease.writer == client => {}
            "cancel" if current.requester_id == client => {}
            _ => return Err("无权处理这条接管申请".into()),
        }
        self.leases.get_mut(path).unwrap().pending = None;
        Ok(())
    }

    fn handover(&mut self, root: &Path, writer: u64) {
        let source = self.leases[root]
            .inherited_from
            .clone()
            .unwrap_or_else(|| root.to_owned());
        let mut touched_paths = Vec::new();
        for (path, lease) in &mut self.leases {
            // 子项目借用父项目的控制权时一起交接。单独持有的子项目保持原状。
            if path == root
                || (path.starts_with(root) && lease.inherited_from.as_ref() == Some(&source))
            {
                lease.writer = writer;
                lease.inherited_from = (path != root).then(|| root.to_owned());
                if lease.pending.is_some_and(|(who, _)| who == writer) {
                    lease.pending = None;
                }
                touched_paths.push(path.clone());
            }
        }
        for path in touched_paths {
            let entry = self.control_generations.entry(path).or_insert(0);
            *entry += 1;
        }
    }

    fn busy(&self, path: &Path) -> bool {
        self.writes.values().any(|(_, w)| overlaps(w, path))
    }

    fn allowed(&self, client: u64, root: &Path, paths: &[PathBuf]) -> bool {
        if !self.live.contains(&client) || self.leases.get(root).is_none_or(|l| l.writer != client)
        {
            return false;
        }
        let protected = |target: &Path| {
            self.leases.iter().any(|(path, l)| {
                if l.writer == client {
                    return false;
                }
                // 父项目已把这个子目录交给当前连接时，以子目录的权限为准。
                if root.starts_with(path) && target.starts_with(root) {
                    return false;
                }
                overlaps(target, path)
            })
        };
        if paths.is_empty() {
            !protected(root)
        } else {
            !paths.iter().any(|p| protected(p))
        }
    }
}

pub(crate) struct Write {
    pub(crate) plugin_uses: Vec<crate::plugins::scope::UseLease>,
    access: Arc<Access>,
    id: u64,
    notify: bool,
}

impl Drop for Write {
    fn drop(&mut self) {
        let mut registry = self.access.registry.lock().unwrap();
        if let Some((_, root)) = registry.writes.remove(&self.id)
            && self.notify
        {
            for (path, lease) in &mut registry.leases {
                if overlaps(&root, path) {
                    lease.revision += 1;
                }
            }
            self.access.updated.send_replace(());
        }
    }
}

pub(crate) struct WatchGuard {
    access: Arc<Access>,
    client: u64,
    root: PathBuf,
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        let mut reg = self.access.registry.lock().unwrap();
        let key = (self.client, self.root.clone());
        if let Some(count) = reg.watches.get_mut(&key) {
            if *count <= 1 {
                reg.watches.remove(&key);
            } else {
                *count -= 1;
            }
        }
    }
}

impl Access {
    pub fn connect(&self, client: u64) {
        self.registry.lock().unwrap().live.insert(client);
    }

    pub fn mark_plugin_negotiated(&self, client: u64) {
        self.registry
            .lock()
            .unwrap()
            .plugin_negotiated_conns
            .insert(client);
    }

    pub fn disconnect(&self, client: u64) {
        let mut reg = self.registry.lock().unwrap();
        reg.live.remove(&client);
        reg.plugin_negotiated_conns.remove(&client);
        reg.watches.retain(|(c, _), _| *c != client);
        let mut released_roots = Vec::new();
        reg.leases.retain(|path, lease| {
            lease.members.remove(&client);
            if lease.writer == client {
                lease.writer = 0;
                lease.pending = None;
                released_roots.push(path.clone());
            } else if lease.pending.is_some_and(|(who, _)| who == client) {
                lease.pending = None;
            }
            !lease.members.is_empty()
        });
        for path in released_roots {
            let entry = reg.control_generations.entry(path).or_insert(0);
            *entry += 1;
        }
        self.updated.send_replace(());
    }

    /// 校验当前连接是否活跃订阅了目标规范工作区（不会自动加入工作区）。
    pub fn watched_root(&self, client: u64, root: &str) -> Result<PathBuf, String> {
        let canon = root_path(root)?;
        let reg = self.registry.lock().unwrap();
        if !reg.live.contains(&client) {
            return Err("连接已关闭".into());
        }
        let active = reg
            .watches
            .get(&(client, canon.clone()))
            .copied()
            .unwrap_or(0)
            > 0;
        if !active {
            return Err("当前连接尚未订阅该工作区".into());
        }
        Ok(canon)
    }

    /// 登记一条存活的工作区 watch 订阅（测试或 `serve` 使用，析构自动释放）。
    #[cfg(test)]
    pub(crate) fn register_watch_for_test(
        self: &Arc<Self>,
        client: u64,
        root: &str,
    ) -> Result<WatchGuard, String> {
        let canon = root_path(root)?;
        let mut reg = self.registry.lock().unwrap();
        if reg.join(client, &canon)? {
            self.updated.send_replace(());
        }
        *reg.watches.entry((client, canon.clone())).or_insert(0) += 1;
        Ok(WatchGuard {
            access: Arc::clone(self),
            client,
            root: canon,
        })
    }

    /// 读取当前工作区控制权交接代次（供 P1a 导入票据与提交核验使用）。
    pub fn control_generation(&self, root: &Path) -> u64 {
        self.registry
            .lock()
            .unwrap()
            .control_generations
            .get(root)
            .copied()
            .unwrap_or(0)
    }

    /// 发布插件目录版本变更通知（独立计数，绝不递增工作区文件 `revision`）。
    pub fn notify_plugin_catalog_changed(&self, root: &Path, plugin_revision: u64) {
        let mut reg = self.registry.lock().unwrap();
        reg.plugin_revisions
            .insert(root.to_path_buf(), plugin_revision);
        drop(reg);
        self.updated.send_replace(());
    }

    pub fn notify_plugin_ui_changed(&self, root: &Path, ui_revision: u64) {
        let mut reg = self.registry.lock().unwrap();
        reg.plugin_ui_revisions
            .insert(root.to_path_buf(), ui_revision);
        drop(reg);
        self.updated.send_replace(());
    }

    #[cfg(test)]
    pub(crate) fn snapshot_for_test(
        &self,
        client: u64,
        root: &Path,
        watch_plugins: bool,
    ) -> Result<WorkspaceAccess, String> {
        self.registry
            .lock()
            .unwrap()
            .snapshot_with_plugins(client, root, watch_plugins)
    }

    #[cfg(test)]
    pub(crate) fn process_for_test(
        &self,
        client: u64,
        root: &Path,
        req: &WorkspaceRequest,
    ) -> Result<WorkspaceAccess, String> {
        self.process(client, root, req)
    }

    // 普通 RPC 和旧版客户端同样受限。未订阅的连接在第一次写入时登记。
    pub fn begin(
        self: &Arc<Self>,
        client: u64,
        root: &str,
        paths: &[PathBuf],
        notify: bool,
    ) -> Result<Write, String> {
        let root = root_path(root)?;
        let paths = paths
            .iter()
            .map(|p| normalized(&root.join(p)))
            .collect::<Result<Vec<_>, _>>()?;
        let mut reg = self.registry.lock().unwrap();
        if reg.join(client, &root)? {
            self.updated.send_replace(());
        }
        if !reg.allowed(client, &root, &paths) {
            return Err(READ_ONLY.into());
        }
        reg.next += 1;
        let id = reg.next;
        reg.writes.insert(id, (client, root));
        Ok(Write {
            plugin_uses: Vec::new(),
            access: Arc::clone(self),
            id,
            notify,
        })
    }

    pub fn whole(self: &Arc<Self>, client: u64, root: &str, notify: bool) -> Result<Write, String> {
        self.begin(client, root, &[], notify)
    }

    pub fn check_auxiliary(&self, client: u64) -> Result<(), String> {
        let reg = self.registry.lock().unwrap();
        if reg
            .leases
            .iter()
            .any(|(root, l)| l.members.contains(&client) && !reg.allowed(client, root, &[]))
        {
            return Err(READ_ONLY.into());
        }
        Ok(())
    }

    fn process(
        &self,
        client: u64,
        root: &Path,
        req: &WorkspaceRequest,
    ) -> Result<WorkspaceAccess, String> {
        let mut reg = self.registry.lock().unwrap();
        if req.action == "watch" {
            if reg.join(client, root)? {
                self.updated.send_replace(());
            }
        } else {
            reg.act(client, root, req)?;
            self.updated.send_replace(());
        }
        reg.snapshot(client, root)
    }

    pub async fn serve(
        self: &Arc<Self>,
        client: u64,
        mut stream: MuxStream,
        mut rbuf: Vec<u8>,
        mut wbuf: Vec<u8>,
    ) {
        let Ok(Some(req)) = read_frame::<_, WorkspaceRequest>(&mut stream, &mut rbuf).await else {
            return;
        };
        let mut changes = self.updated.subscribe();
        let mut permit = None;
        let mut watch_guard = None;
        let result = root_path(&req.workspace_root).and_then(|root| {
            let state = if req.action == "local_write" {
                let paths = req.paths.iter().map(PathBuf::from).collect::<Vec<_>>();
                permit = Some(self.begin(client, &req.workspace_root, &paths, true)?);
                self.registry.lock().unwrap().snapshot(client, &root)?
            } else {
                let st = self.process(client, &root, &req)?;
                if req.action == "watch" {
                    let mut reg = self.registry.lock().unwrap();
                    *reg.watches.entry((client, root.clone())).or_insert(0) += 1;
                    let enriched = reg.snapshot_with_plugins(client, &root, req.watch_plugins)?;
                    drop(reg);
                    watch_guard = Some(WatchGuard {
                        access: Arc::clone(self),
                        client,
                        root: root.clone(),
                    });
                    enriched
                } else {
                    st
                }
            };
            Ok((root, state))
        });
        let (root, mut last) = match result {
            Ok(pair) => pair,
            Err(error) => {
                let _ = write_frame(
                    &mut stream,
                    &WorkspaceAccess {
                        error,
                        ..Default::default()
                    },
                    &mut wbuf,
                )
                .await;
                return;
            }
        };
        if write_frame(&mut stream, &last, &mut wbuf).await.is_err() {
            return;
        }
        if let Some(guard) = permit {
            // 本机原子保存期间不交接。结束帧和断流都会释放许可。
            let _ = read_frame::<_, WorkspaceRequest>(&mut stream, &mut rbuf).await;
            drop(guard);
            return;
        }
        if req.action != "watch" {
            return;
        }
        loop {
            tokio::select! {
                _ = read_frame::<_, WorkspaceRequest>(&mut stream, &mut rbuf) => break,
                change = changes.changed() => {
                    if change.is_err() { break; }
                    let Ok(next) = self.registry.lock().unwrap().snapshot_with_plugins(client, &root, req.watch_plugins) else { break };
                    if next != last {
                        if write_frame(&mut stream, &next, &mut wbuf).await.is_err() { break; }
                        last = next;
                    }
                }
            }
        }
        drop(watch_guard);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(
        access: &Access,
        client: u64,
        root: &Path,
        action: &str,
        ticket: u64,
    ) -> WorkspaceAccess {
        access
            .process(
                client,
                root,
                &WorkspaceRequest {
                    action: action.to_owned(),
                    ticket,
                    ..Default::default()
                },
            )
            .unwrap()
    }

    #[test]
    fn child_first_only_protects_paths_inside_the_subproject() {
        let access = Arc::new(Access::default());
        access.connect(1);
        access.connect(2);
        let root = root_path(env!("CARGO_MANIFEST_DIR")).unwrap();
        let child = root.join("src");
        let project = root.to_str().unwrap();
        change(&access, 1, &child, "watch", 0);
        let parent = change(&access, 2, &root, "watch", 0);
        assert_eq!(parent.writer_id, 2);
        assert_eq!(parent.blocked_paths, vec![child.to_string_lossy()]);
        assert!(
            access
                .begin(2, project, &["src/new.txt".into()], false)
                .is_err()
        );
        assert!(
            access
                .begin(2, project, &["Cargo.toml".into()], false)
                .is_ok()
        );
        assert!(access.whole(2, project, false).is_err());
        assert!(access.whole(1, child.to_str().unwrap(), false).is_ok());
        access.disconnect(1);
        assert!(access.whole(2, project, false).is_ok());
    }

    #[test]
    fn inherited_child_follows_parent_until_explicit_handoff() {
        let access = Arc::new(Access::default());
        for id in 1..=3 {
            access.connect(id);
        }
        let root = root_path(env!("CARGO_MANIFEST_DIR")).unwrap();
        let child = root.join("src");
        change(&access, 1, &root, "watch", 0);
        change(&access, 2, &root, "watch", 0);
        assert_eq!(change(&access, 3, &child, "watch", 0).writer_id, 1);
        let pending = change(&access, 2, &root, "request", 0);
        let state = change(&access, 1, &root, "accept", pending.ticket);
        assert_eq!(state.writer_id, 2);
        assert!(access.whole(2, root.to_str().unwrap(), false).is_ok());
        change(&access, 2, &root, "release", 0);
        assert_eq!(change(&access, 3, &child, "watch", 0).writer_id, 0);
        change(&access, 2, &root, "request", 0);
        assert!(access.whole(2, root.to_str().unwrap(), false).is_ok());
        let request = change(&access, 3, &child, "request", 0);
        let state = change(&access, 2, &root, "watch", 0);
        assert_eq!(state.ticket, request.ticket);
        assert_eq!(Path::new(&state.requested_root), child);
        change(&access, 2, &root, "accept", state.ticket);
        assert!(access.whole(3, child.to_str().unwrap(), false).is_ok());
        assert!(access.whole(2, root.to_str().unwrap(), false).is_err());
    }

    #[test]
    fn background_write_survives_transport_disconnect() {
        let access = Arc::new(Access::default());
        let project = env!("CARGO_MANIFEST_DIR");
        let root = root_path(project).unwrap();
        access.connect(1);
        let task = access.whole(1, project, true).unwrap();
        access.disconnect(1);
        access.connect(2);
        assert_eq!(change(&access, 2, &root, "watch", 0).writer_id, 0);
        assert!(access.whole(2, project, true).is_err());
        drop(task);
        assert_eq!(change(&access, 2, &root, "request", 0).writer_id, 2);
        assert!(access.whole(2, project, true).is_ok());
    }
}
