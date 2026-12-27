//! 只保存本机文件和界面状态。服务端会话按 ID 读取，终端输入和凭据不落盘。

use super::*;
use harnix_editor::{LineEnding, LoadedMeta, TextEncoding, compute_sha256_hex};
use serde::{Deserialize, Serialize};
use std::{fs, io};

#[derive(Serialize, Deserialize, Default)]
struct Recent {
    projects: Vec<PathBuf>,
    lite: Option<PathBuf>,
}

pub fn state_directory() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("HARNIX_STATE_DIR") {
        return Some(dir.into());
    }
    #[cfg(target_os = "windows")]
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Harnix");
    #[cfg(not(target_os = "windows"))]
    let base = PathBuf::from(std::env::var_os("HOME")?).join(".harnix");
    Some(base.join("desktop"))
}

pub fn last_location(dir: &Path) -> Option<(AppMode, PathBuf)> {
    let recent: Recent = read(&dir.join("recent.json")).ok()?;
    if let Some(path) = recent.lite {
        return Some((AppMode::LiteSingleFile, path));
    }
    recent
        .projects
        .into_iter()
        .find(|p| p.is_dir())
        .map(|p| (AppMode::FullWorkspace, p))
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Snapshot {
    tabs: Vec<Tab>,
    active: usize,
    rail: bool,
    rail_width: f32,
    drawer: bool,
    panel: DrawerTab,
    panels: Vec<DrawerTab>,
    wide: bool,
    manual: bool,
    drawer_width: f32,
    tree: bool,
    tree_width: f32,
    outline: bool,
    split: bool,
    light: bool,
    english: bool,
    session: String,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Tab {
    path: PathBuf,
    cursor: usize,
    scroll_col: usize,
    scroll: [f32; 2],
    preview: bool,
    #[serde(skip)]
    revision: Option<(u64, u64)>,
    draft: Option<Draft>,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Draft {
    disk_sha: String,
    text: String,
    encoding: TextEncoding,
    ending: LineEnding,
}

pub(super) struct Recovery {
    pub dir: PathBuf,
    path: PathBuf,
    lock: fs::File,
    last: Option<Snapshot>,
    checked: Option<Instant>,
}

pub(super) fn read<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    serde_json::from_reader(io::BufReader::new(fs::File::open(path)?)).map_err(io::Error::other)
}
pub(super) fn write<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    use std::io::Write;
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    let mut out = io::BufWriter::new(&mut temp);
    serde_json::to_writer(&mut out, value)?;
    out.flush()?;
    drop(out);
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    Ok(())
}
pub(super) fn private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(dir)?;
    if dir.is_symlink() {
        return Err(io::Error::other("恢复目录不能是符号链接"));
    }
    Ok(())
}

pub(super) fn canonical_project(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub(super) fn recent_projects(dir: &Path) -> Vec<PathBuf> {
    let recent: Recent = read(&dir.join("recent.json")).unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    recent
        .projects
        .into_iter()
        .filter(|path| path.is_dir())
        .map(|path| canonical_project(&path))
        .filter(|path| seen.insert(path.clone()))
        .take(8)
        .collect()
}

pub(super) fn touch_recent(dir: &Path, current: Option<&Path>) -> Vec<PathBuf> {
    let path = dir.join("recent.json");
    let mut recent: Recent = read(&path).unwrap_or_default();
    let current = current.map(canonical_project);
    let mut seen = std::collections::HashSet::new();
    if let Some(current) = &current {
        seen.insert(current.clone());
    }
    let mut projects = Vec::new();
    for project in recent.projects {
        if !project.is_dir() {
            continue;
        }
        let project = canonical_project(&project);
        if seen.insert(project.clone()) {
            projects.push(project);
        }
    }
    if let Some(current) = &current {
        projects.insert(0, current.clone());
    }
    projects.truncate(8);
    recent.projects = projects;
    let _ = private_dir(dir);
    let _ = write(&path, &recent);
    recent
        .projects
        .into_iter()
        .filter(|project| Some(project) != current.as_ref())
        .collect()
}

impl Drop for Recovery {
    fn drop(&mut self) {
        // 立即释放锁。启动子进程时，文件描述符的最后一份副本可能稍后才关闭。
        let _ = self.lock.unlock();
    }
}

impl Recovery {
    fn open(dir: &Path, stem: &str, lite: bool) -> io::Result<(Self, Option<Snapshot>)> {
        // 首个窗口沿用原文件名。后开的窗口各用一份，重启优先找回有草稿的那份。
        let mut fallback = None;
        for index in 0_u64.. {
            let path = if index == 0 {
                dir.join(format!("{stem}.json"))
            } else {
                dir.join(format!("{stem}-{index}.json"))
            };
            let lock_path = path.with_extension("lock");
            if fallback.is_some() && !lock_path.try_exists()? && !path.try_exists()? {
                break;
            }
            let lock = fs::File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(lock_path)?;
            match lock.try_lock() {
                Ok(()) => {}
                Err(fs::TryLockError::WouldBlock) if !lite => continue,
                Err(fs::TryLockError::WouldBlock) => {
                    return Err(io::Error::other("这个文件的草稿正在另一个窗口使用"));
                }
                Err(fs::TryLockError::Error(e)) => return Err(e),
            }
            let state: Option<Snapshot> = if path.try_exists()? {
                Some(read(&path)?)
            } else {
                None
            };
            let recovery = Self {
                dir: dir.into(),
                path,
                lock,
                last: None,
                checked: None,
            };
            if lite
                || state
                    .as_ref()
                    .is_some_and(|s| s.tabs.iter().any(|t| t.draft.is_some()))
            {
                return Ok((recovery, state));
            }
            if fallback.is_none() {
                fallback = Some((recovery, state));
            }
        }
        fallback.ok_or_else(|| io::Error::other("没有可用的草稿文件"))
    }
}

impl DesktopState {
    pub fn enable_recovery(&mut self, dir: &Path) {
        self.hosts.set_state_dir(dir);
        if let Err(e) = self.begin_recovery(dir) {
            self.status_notice = format!("无法启用草稿恢复。{e}");
        }
    }
    fn begin_recovery(&mut self, dir: &Path) -> io::Result<()> {
        private_dir(dir)?;
        let lite = self.mode == AppMode::LiteSingleFile;
        let key = if lite {
            self.files
                .lite_target
                .clone()
                .or_else(|| self.tabs.first().map(|tab| tab.path.clone()))
                .unwrap_or_else(|| self.workspace_root.clone())
        } else {
            self.workspace_root.clone()
        };
        let key = canonical_project(&key);
        let hash = compute_sha256_hex(key.as_os_str().as_encoded_bytes());
        let stem = format!("{}-{hash}", if lite { "file" } else { "project" });
        let (recovery, state) = Recovery::open(dir, &stem, lite)?;
        if let Some(state) = state {
            self.restore(state);
        }
        self.recovery = Some(recovery);
        let index = dir.join("recent.json");
        let mut recent: Recent = read(&index).unwrap_or_default();
        recent.lite = lite.then(|| key.clone());
        let mut seen = std::collections::HashSet::new();
        let mut projects = Vec::new();
        for project in recent.projects {
            if !project.is_dir() {
                continue;
            }
            let project = canonical_project(&project);
            if !lite && project == key {
                continue;
            }
            if seen.insert(project.clone()) {
                projects.push(project);
            }
        }
        recent.projects = projects;
        recent.projects.truncate(8);
        self.files.recent = recent.projects.clone();
        if !lite {
            recent.projects.insert(0, key);
        }
        write(&index, &recent)
    }

    fn restore(&mut self, state: Snapshot) {
        let mut active = None;
        let mut first_conflict = None;
        for (index, record) in state.tabs.into_iter().enumerate() {
            let path = record.path;
            if !path.is_absolute() {
                continue;
            }
            let existing = self.tabs.iter().position(|t| t.path == path);
            if let Some(draft) = record.draft {
                let meta = LoadedMeta {
                    encoding: draft.encoding,
                    line_ending: draft.ending,
                    disk_sha256: draft.disk_sha.clone(),
                    total_bytes: draft.text.len() as u64,
                };
                let mut doc = EditorDocument::from_loaded_text(&draft.text, meta);
                doc.update_disk_base(draft.disk_sha);
                let tab = TabDoc::from_loaded(path.clone(), doc);
                if let Some(idx) = existing {
                    self.tabs[idx] = tab;
                } else {
                    self.tabs.push(tab);
                }
            } else if existing.is_none() && path.is_file() {
                self.open_file(&path);
            }
            let Some(idx) = self.tabs.iter().position(|t| t.path == path) else {
                continue;
            };
            if index == state.active {
                active = Some(idx);
            }
            let tab = &mut self.tabs[idx];
            if tab.doc.is_dirty()
                && !matches!(
                    LocalDiskBackend.check_external_change(&path, tab.doc.disk_sha256(), true),
                    Ok(ExternalChangeState::Unchanged)
                )
            {
                tab.conflicted = true;
                first_conflict.get_or_insert(idx);
            }
            tab.cursors
                .set_single(tab.doc.clamp_char_boundary(record.cursor));
            tab.scroll_col = record.scroll_col.min(tab.doc.byte_len());
            tab.viewport.set_scroll_col(tab.scroll_col);
            tab.markdown_preview = record.preview && tab.cached_markdown.is_some();
            tab.scroll.set(record.scroll);
            tab.restore_scroll = Some(record.scroll);
        }
        self.active_tab = first_conflict.or(active).unwrap_or(self.active_tab);
        self.left_rail_open = state.rail;
        self.left_rail_width = state.rail_width;
        self.drawer_tabs = state.panels;
        self.drawer_tabs.retain(|t| {
            !matches!(
                t,
                DrawerTab::Settings
                    | DrawerTab::Launcher
                    | DrawerTab::Search
                    | DrawerTab::Subagents
            )
        });
        let modal_panel = matches!(
            state.panel,
            DrawerTab::Settings | DrawerTab::Launcher | DrawerTab::Search | DrawerTab::Subagents
        );
        // 旧快照可能把弹窗当成抽屉标签存过；有有效抽屉标签就恢复并保持抽屉打开，
        // 只有确实没有可用标签时才回退到 Files 并收起抽屉。
        let has_valid_panel = !self.drawer_tabs.is_empty();
        let panel = if modal_panel {
            if self.drawer_tabs.contains(&DrawerTab::Files) {
                DrawerTab::Files
            } else {
                self.drawer_tabs
                    .first()
                    .copied()
                    .unwrap_or(DrawerTab::Files)
            }
        } else {
            state.panel
        };
        self.show_tab(panel);
        self.settings_open = false;
        self.launcher_open = false;
        self.global_search_open = false;
        self.drawer_open = state.drawer && (!modal_panel || has_valid_panel);
        self.drawer_wide = state.wide;
        self.drawer_manual = state.manual;
        self.drawer_width = state.drawer_width;
        self.tree_width = state.tree_width;
        self.embedded_tree_open = state.tree;
        self.outline_open = state.outline;
        self.split_preview = state.split;
        self.theme_kind = if state.light {
            ThemeKind::Light
        } else {
            ThemeKind::Dark
        };
        self.locale = if state.english {
            Locale::EnUs
        } else {
            Locale::ZhCn
        };
        self.agent_active_session_id = state.session;
        if first_conflict.is_some() {
            self.show_tab(DrawerTab::Files);
            self.show_recovered_conflict();
        } else if self.tabs.iter().any(|t| t.doc.is_dirty()) {
            self.status_notice = "已找回未保存的草稿".into();
        }
    }
    fn show_recovered_conflict(&mut self) -> bool {
        let idx = self.active_tab;
        let Some(tab) = self.tabs.get_mut(idx) else {
            return false;
        };
        if !std::mem::take(&mut tab.conflicted) {
            return false;
        }
        self.conflict_prompt = Some(ConflictPrompt {
            path: tab.path.clone(),
            tab_idx: idx,
            preview: None,
        });
        editor_bar::toggle_conflict_preview(self);
        true
    }

    fn snapshot_state(&self, discard: bool) -> Snapshot {
        let tabs = self
            .tabs
            .iter()
            .filter(|t| t.remote_rel_path.is_none())
            .map(|t| Tab {
                path: t.path.clone(),
                cursor: t.cursors.primary(),
                scroll_col: t.scroll_col,
                scroll: t.scroll.get(),
                preview: t.markdown_preview,
                revision: (!discard && t.doc.is_dirty()).then(|| (t.id, t.doc.revision())),
                draft: None,
            })
            .collect();
        Snapshot {
            tabs,
            active: self.active_tab,
            rail: self.left_rail_open,
            rail_width: self.left_rail_width,
            drawer: self.drawer_open,
            panel: self.drawer_tab,
            panels: self.drawer_tabs.clone(),
            wide: self.drawer_wide,
            manual: self.drawer_manual,
            drawer_width: self.drawer_width,
            tree: self.embedded_tree_open,
            tree_width: self.tree_width,
            outline: self.outline_open,
            split: self.split_preview,
            light: self.theme_kind == ThemeKind::Light,
            english: self.locale == Locale::EnUs,
            session: self.agent_active_session_id.clone(),
        }
    }
    pub(super) fn checkpoint(&mut self, discard: bool) {
        if self.recovery.is_none() || self.snapshot.is_remote {
            return;
        }
        let mut snapshot = self.snapshot_state(discard);
        let recovery = self.recovery.as_mut().unwrap();
        recovery.checked = Some(Instant::now());
        if recovery.last.as_ref() == Some(&snapshot) {
            return;
        }
        for (record, tab) in snapshot
            .tabs
            .iter_mut()
            .zip(self.tabs.iter().filter(|t| t.remote_rel_path.is_none()))
        {
            if record.revision.is_some() {
                if !tab.doc.is_stream_done() || tab.doc.stream_error().is_some() {
                    return;
                }
                record.draft = Some(Draft {
                    text: tab.doc.export_string(),
                    disk_sha: tab.doc.disk_sha256().into(),
                    encoding: tab.doc.encoding(),
                    ending: tab.doc.line_ending(),
                });
            }
        }
        match write(&recovery.path, &snapshot) {
            Ok(()) => {
                for tab in &mut snapshot.tabs {
                    tab.draft = None;
                }
                recovery.last = Some(snapshot);
            }
            Err(e) => self.status_notice = format!("草稿备份失败，请手动保存。{e}"),
        }
    }
    pub(super) fn finish_recovery(&mut self) {
        self.checkpoint(true);
        self.recovery = None;
    }
}

pub(super) fn poll(s: &mut DesktopState, tx: &mut Tx) -> bool {
    if let Some(recovery) = &s.recovery
        && !s.snapshot.is_remote
    {
        tx.wake_after(Duration::from_millis(250));
        if recovery
            .checked
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(250))
        {
            s.checkpoint(false);
        }
    }
    if !s.editor_visible() {
        s.last_view = None;
        return false;
    }
    let changed = s.show_recovered_conflict();
    if let Some(tab) = s.tabs.get_mut(s.active_tab) {
        let view = (tab.id, tab.markdown_preview, s.split_preview);
        if s.last_view != Some(view) && tab.doc.is_stream_done() {
            let [code, preview] = tab
                .restore_scroll
                .take()
                .unwrap_or_else(|| tab.scroll.get());
            if !tab.markdown_preview || s.split_preview {
                tx.scroll_to_y("editor-viewport", code);
            }
            if tab.markdown_preview || s.split_preview {
                tx.scroll_to_y("markdown-preview-viewport", preview);
            }
            s.last_view = Some(view);
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(drawer: bool, panel: DrawerTab, panels: Vec<DrawerTab>) -> Snapshot {
        Snapshot {
            tabs: Vec::new(),
            active: 0,
            rail: true,
            rail_width: 220.,
            drawer,
            panel,
            panels,
            wide: false,
            manual: false,
            drawer_width: 512.,
            tree: true,
            tree_width: 210.,
            outline: false,
            split: false,
            light: false,
            english: false,
            session: String::new(),
        }
    }

    #[test]
    fn legacy_modal_panel_restores_drawer_when_valid_tabs_exist() {
        let mut state =
            DesktopState::new(AppMode::FullWorkspace, None, None, false, Instant::now());
        state.restore(snapshot(
            true,
            DrawerTab::Search,
            vec![DrawerTab::Files, DrawerTab::Review],
        ));
        assert!(state.drawer_open);
        assert_eq!(state.drawer_tab, DrawerTab::Files);
        assert!(state.drawer_tabs.contains(&DrawerTab::Review));
        assert!(!state.global_search_open);
    }

    #[test]
    fn legacy_modal_panel_falls_back_to_valid_tab() {
        let mut state =
            DesktopState::new(AppMode::FullWorkspace, None, None, false, Instant::now());
        state.restore(snapshot(true, DrawerTab::Launcher, vec![DrawerTab::Review]));
        assert!(state.drawer_open);
        assert_eq!(state.drawer_tab, DrawerTab::Review);
        assert!(!state.launcher_open);
    }

    #[test]
    fn legacy_modal_panel_without_valid_tabs_closes_drawer() {
        let mut state =
            DesktopState::new(AppMode::FullWorkspace, None, None, false, Instant::now());
        state.restore(snapshot(
            true,
            DrawerTab::Settings,
            vec![DrawerTab::Settings, DrawerTab::Search],
        ));
        assert!(!state.drawer_open);
        assert_eq!(state.drawer_tab, DrawerTab::Files);
        assert!(!state.settings_open);
    }

    #[test]
    fn collapsed_drawer_snapshot_stays_collapsed() {
        let mut state =
            DesktopState::new(AppMode::FullWorkspace, None, None, false, Instant::now());
        state.restore(snapshot(false, DrawerTab::Review, vec![DrawerTab::Review]));
        assert!(!state.drawer_open);
        assert_eq!(state.drawer_tab, DrawerTab::Review);
    }
}
