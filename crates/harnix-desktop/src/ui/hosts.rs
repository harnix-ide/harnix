//! 一个目标独占一份工作区状态和客户端。切走时仍接收该连接的事件。
use super::*;
use serde::{Deserialize, Serialize};
use std::{io, mem};

mod picker;
pub(super) use picker::view;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct Profile {
    alias: String,
    address: String,
    user: String,
    port: Option<u16>,
    jump: String,
    workspace: String,
    config: String,
}

fn name(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "._-".contains(ch))
}

fn address(value: &str) -> bool {
    name(value) || value.parse::<std::net::Ipv6Addr>().is_ok()
}

fn valid_jump(jump: &str) -> bool {
    let dest = match jump.split_once('@') {
        Some((user, dest)) if name(user) => dest,
        Some(_) => return false,
        None => jump,
    };
    let valid_port = |port: &str| port.parse::<u16>().is_ok_and(|v| v > 0);
    if let Some((ipv6, rest)) = dest.strip_prefix('[').and_then(|s| s.split_once(']')) {
        return ipv6.parse::<std::net::Ipv6Addr>().is_ok()
            && (rest.is_empty() || rest.strip_prefix(':').is_some_and(valid_port));
    }
    dest.split_once(':')
        .map_or_else(|| name(dest), |(host, port)| name(host) && valid_port(port))
}

impl Profile {
    fn target(&self) -> RemoteTarget {
        let mut args = Vec::new();
        if let Some(port) = self.port {
            args.extend(["-o".into(), format!("Port={port}")]);
        }
        if !self.jump.is_empty() {
            args.extend(["-o".into(), format!("ProxyJump={}", self.jump)]);
        }
        RemoteTarget {
            host: if self.user.is_empty() {
                self.address.clone()
            } else {
                format!("{}@{}", self.user, self.address)
            },
            remote_workspace: self.workspace.clone(),
            ssh_config: (!self.config.is_empty()).then(|| self.config.clone().into()),
            extra_ssh_args: args,
            ..Default::default()
        }
    }

    fn valid(&self) -> bool {
        !self.alias.trim().is_empty()
            && address(&self.address)
            && (self.user.is_empty() || name(&self.user))
            && self.port != Some(0)
            && (self.jump.is_empty() || self.jump.split(',').all(valid_jump))
            && !self.workspace.is_empty()
            && [&self.alias, &self.workspace, &self.config]
                .iter()
                .all(|v| !v.contains(char::is_control))
    }
}

#[derive(Default)]
pub(super) struct Manager {
    // 只有前台工作区持有这个列表。换到另一台主机时一起移交，避免嵌套。
    pub parked: Vec<DesktopState>,
    dir: Option<PathBuf>,
    profiles: Vec<Profile>,
    search: TextEdit,
    editing: bool,
    index: Option<usize>,
    fields: [TextEdit; 7],
    error: String,
}

fn read_profiles(path: &Path) -> io::Result<Vec<Profile>> {
    let rows: Vec<Profile> = match recovery::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        other => other?,
    };
    if !rows.iter().all(Profile::valid) {
        return Err(io::Error::other("SSH 主机配置有误，请检查 ssh-hosts.json"));
    }
    Ok(rows)
}

impl Manager {
    fn load(&mut self) {
        self.error.clear();
        if let Some(dir) = &self.dir {
            match read_profiles(&dir.join("ssh-hosts.json")) {
                Ok(rows) => self.profiles = rows,
                Err(e) => self.error = e.to_string(),
            }
        }
    }

    fn persist(&mut self, rows: Vec<Profile>) -> io::Result<()> {
        let dir = self
            .dir
            .as_ref()
            .ok_or_else(|| io::Error::other("没有可用的桌面配置目录"))?;
        recovery::private_dir(dir)?;
        let lock = std::fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("ssh-hosts.lock"))?;
        lock.try_lock()
            .map_err(|_| io::Error::other("其他窗口正在保存主机，请稍后再试"))?;
        let path = dir.join("ssh-hosts.json");
        if read_profiles(&path)? != self.profiles {
            return Err(io::Error::other("主机列表已更新，请重新打开后编辑"));
        }
        recovery::write(&path, &rows)?;
        self.profiles = rows;
        Ok(())
    }

    fn edit(&mut self, index: Option<usize>, tx: &mut Tx) {
        self.editing = true;
        self.index = index;
        self.error.clear();
        self.fields = match index.map(|i| &self.profiles[i]) {
            Some(h) => [
                TextEdit::new(&h.alias),
                TextEdit::new(&h.address),
                TextEdit::new(&h.user),
                TextEdit::new(h.port.map(|n| n.to_string()).unwrap_or_default()),
                TextEdit::new(&h.jump),
                TextEdit::new(&h.workspace),
                TextEdit::new(&h.config),
            ],
            None => ["", "", "", "22", "", ".", ""].map(TextEdit::new),
        };
        tx.focus("ssh-alias", false);
    }

    pub(super) fn alias(&self, target: &RemoteTarget) -> String {
        self.profiles
            .iter()
            .find(|p| p.target() == *target)
            .map_or_else(|| target.host.clone(), |p| p.alias.clone())
    }
}

impl DesktopState {
    pub fn enable_hosts(&mut self, dir: &Path) {
        self.hosts.dir = Some(dir.to_owned());
        self.hosts.load();
    }

    pub fn set_initial_remote(&mut self, target: RemoteTarget) {
        self.snapshot.is_remote = true;
        self.snapshot.remote_host = target.host.clone();
        self.snapshot.status_label = self.tr("正在连接…", "Connecting…").into();
        self.snapshot.endpoint_label = format!("ssh:{}", target.host);
        self.remote = Some(target);
    }

    pub(super) fn remote_name(&self) -> String {
        self.remote.as_ref().map_or_else(
            || self.snapshot.remote_host.clone(),
            |target| self.hosts.alias(target),
        )
    }

    pub(super) fn open_hosts(&mut self, tx: Option<&mut Tx>) {
        self.blur_text_inputs(None);
        self.hosts.search = TextEdit::new("");
        self.hosts.editing = false;
        self.hosts.load();
        self.dialog = Some(conversation::Dialog::Hosts);
        if let Some(tx) = tx {
            tx.focus("ssh-search", false);
        }
    }

    pub(super) fn save_host(&mut self, tx: &mut Tx) {
        let [alias, address, user, port, jump, workspace, config] = self
            .hosts
            .fields
            .each_ref()
            .map(|v| v.text.trim().to_string());
        let row = Profile {
            alias,
            address,
            user,
            port: (!port.is_empty()).then(|| port.parse().unwrap_or(0)),
            jump,
            workspace: if workspace.is_empty() {
                ".".into()
            } else {
                workspace
            },
            config,
        };
        let mut rows = self.hosts.profiles.clone();
        if !row.valid() {
            self.hosts.error = self
                .tr(
                    "请检查别名、地址、用户和跳板机。端口可留空或填 1–65535。",
                    "Check alias, host, user and jump. Port must be blank or 1–65535.",
                )
                .into();
            return;
        }
        if rows.iter().enumerate().any(|(i, p)| {
            Some(i) != self.hosts.index && p.alias.to_lowercase() == row.alias.to_lowercase()
        }) {
            self.hosts.error = self
                .tr("这个主机别名已被使用", "Alias already in use")
                .into();
            return;
        }
        if let Some(index) = self.hosts.index {
            rows[index] = row;
        } else {
            rows.push(row);
        }
        if let Err(e) = self.hosts.persist(rows) {
            self.hosts.error = e.to_string();
        } else {
            self.open_hosts(Some(tx));
        }
    }

    fn new_workspace(&self, remote: Option<RemoteTarget>) -> DesktopState {
        let client = self
            .workspace_start
            .clone()
            .map(|(dir, bin)| match &remote {
                Some(target) => DaemonClientHandle::start_remote(dir, bin, target.clone()),
                None => DaemonClientHandle::start(dir, bin),
            });
        let tree = if remote.is_none() {
            WorkspaceTree::open(self.workspace_root.clone()).ok()
        } else {
            None
        };
        let mut next = Self::new(AppMode::FullWorkspace, tree, client, false, self.proc_start);
        next.workspace_start = self.workspace_start.clone();
        next.workspace_root = self.workspace_root.clone();
        if let Some(target) = remote {
            next.set_initial_remote(target);
        } else if let Some(dir) = &self.hosts.dir {
            next.enable_recovery(dir);
        }
        next
    }

    pub(super) fn switch_workspace(&mut self, remote: Option<RemoteTarget>) {
        self.blur_text_inputs(None);
        self.dialog = None;
        if self.remote == remote {
            return;
        }
        self.checkpoint(false);
        self.terminal.focus_on_open = None;
        self.last_view = None;
        let mut next = match self.hosts.parked.iter().position(|s| s.remote == remote) {
            Some(index) => self.hosts.parked.swap_remove(index),
            None => self.new_workspace(remote),
        };
        let mut hosts = mem::take(&mut self.hosts);
        next.locale = self.locale;
        next.theme_kind = self.theme_kind;
        next.last_layout.set(self.last_layout.get());
        next.left_rail_width = self.left_rail_width;
        next.drawer_width = self.drawer_width;
        next.drawer_manual = self.drawer_manual;
        next.drawer_wide = self.drawer_wide;
        next.left_rail_open = self.left_rail_open;
        next.startup_exit_code = self.startup_exit_code.clone();
        mem::swap(self, &mut next);
        hosts.parked.push(next);
        self.hosts = hosts;
    }

    pub(super) fn choose_host(&mut self, remote: Option<RemoteTarget>, tx: &mut Tx) {
        tx.blur();
        self.switch_workspace(remote);
        self.ssh_details = false;
        self.terminal.page = 0;
        self.show_tab(DrawerTab::Remote);
        if self.snapshot.is_remote
            && !self.snapshot.connected
            && !self.snapshot.connecting
            && !self.snapshot.reconnecting
            && let Some(client) = &self.client
        {
            client.reconnect();
        } else if self.snapshot.connected
            && self.initial_sync_sent
            && !self.pty_attached
            && self.pty_session_id.is_none()
        {
            self.activate_tab(DrawerTab::Remote);
        }
    }
}

impl DesktopState {
    pub(super) fn host_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        match ev.key {
            Key::Escape => {
                self.dialog = None;
                tx.blur();
            }
            Key::Enter if self.hosts.editing => self.save_host(tx),
            _ => return false,
        }
        true
    }

    pub(super) fn disconnect_remote(&mut self) {
        if self.remote.is_none() {
            return;
        }
        if let Some(client) = &self.client {
            client.disconnect();
        }
        self.snapshot.connected = false;
        self.snapshot.connecting = false;
        self.snapshot.reconnecting = false;
        self.snapshot.status_label = self.tr("已断开", "Disconnected").into();
        self.pty_attached = false;
        self.remember_split();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> Profile {
        Profile {
            alias: "开发".into(),
            address: "dev.lan".into(),
            user: "alice".into(),
            port: Some(2222),
            jump: "ops@jump:22".into(),
            workspace: "/project".into(),
            config: "".into(),
        }
    }

    #[test]
    fn ssh_hosts_validate_before_building_ssh_options() {
        let p = profile();
        assert!(p.valid());
        for address in ["-V", "user@host", "bad host", "host:2000"] {
            assert!(
                !Profile {
                    address: address.into(),
                    ..p.clone()
                }
                .valid()
            );
        }
        for jump in ["jump:0", "a,host:65536", "user@-host", "jump\noption"] {
            assert!(
                !Profile {
                    jump: jump.into(),
                    ..p.clone()
                }
                .valid()
            );
        }
        assert!(
            Profile {
                jump: "ops@[::1]:2222,bastion".into(),
                ..p.clone()
            }
            .valid()
        );
        let mut edited = p.clone();
        edited.alias = "renamed".into();
        assert_eq!(edited.target(), p.target());
        edited.jump.clear();
        assert_ne!(edited.target(), p.target());
    }

    #[test]
    fn ssh_hosts_stale_window_and_invalid_json_cannot_overwrite_saved_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let window = || Manager {
            dir: Some(dir.path().into()),
            ..Default::default()
        };
        let mut first = window();
        let mut second = window();
        first.persist(vec![profile()]).unwrap();
        assert!(second.persist(Vec::new()).is_err());
        second.load();
        assert_eq!(second.profiles.len(), 1);
        let path = dir.path().join("ssh-hosts.json");
        std::fs::write(&path, "[bad").unwrap();
        assert!(second.persist(Vec::new()).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "[bad");
    }
}
