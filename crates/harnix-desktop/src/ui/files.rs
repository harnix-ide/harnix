use super::*;
use rune::{CloseResponse, FileDialogOptions, QuitResponse};

#[derive(Default)]
pub(super) struct FileState {
    pub pending: Option<Pending>,
    pub directory: Option<PathBuf>,
    pub lite_target: Option<PathBuf>,
    pub recent: Vec<PathBuf>,
    input: TextEdit,
    error: String,
    checked: Option<Instant>,
    pub remote_jump: Option<(String, TextPosition)>,
}

pub(super) enum Pending {
    Tab(usize),
    Window,
    Quit,
    Switch(PathBuf),
    Menu,
    Edit(Op),
    Delete(PathBuf),
}

fn window_dirty(s: &DesktopState) -> bool {
    std::iter::once(s)
        .chain(&s.hosts.parked)
        .any(|w| w.tabs.iter().any(|t| t.doc.is_dirty()))
}

fn finish_window(s: &mut DesktopState) {
    for w in &mut s.hosts.parked {
        w.finish_recovery();
    }
    s.finish_recovery();
}

fn save_window(s: &mut DesktopState) -> bool {
    if !s.save_all() {
        return false;
    }
    for w in &mut s.hosts.parked {
        if !w.save_all() {
            let target = w.remote.clone();
            s.switch_workspace(target);
            return false;
        }
    }
    true
}

pub(super) fn request_close(s: &mut DesktopState, tx: &mut Tx) -> CloseResponse {
    if window_dirty(s) {
        s.blur_text_inputs(Some(tx));
        s.files.pending = Some(Pending::Window);
        CloseResponse::Defer
    } else {
        finish_window(s);
        CloseResponse::Close
    }
}
pub(super) fn request_quit(s: &mut DesktopState, tx: &mut Tx) -> QuitResponse {
    if window_dirty(s) {
        s.blur_text_inputs(Some(tx));
        s.files.pending = Some(Pending::Quit);
        QuitResponse::Defer
    } else {
        finish_window(s);
        QuitResponse::Quit
    }
}
pub(super) fn cancel(s: &mut DesktopState, tx: &mut Tx) {
    s.blur_text_inputs(Some(tx));
    if matches!(s.files.pending.take(), Some(Pending::Quit)) {
        tx.cancel_quit();
    }
}
pub(super) fn finish(s: &mut DesktopState, save: bool, tx: &mut Tx) {
    let Some(action) = s.files.pending.take() else {
        return;
    };
    if save {
        let done = if let Pending::Tab(idx) = action {
            s.active_tab = idx;
            s.save_active(false);
            s.tabs.get(idx).is_some_and(|t| !t.doc.is_dirty())
        } else if matches!(action, Pending::Window | Pending::Quit) {
            save_window(s)
        } else {
            s.save_all()
        };
        if !done {
            if matches!(action, Pending::Quit) {
                tx.cancel_quit();
            }
            if s.mode == AppMode::FullWorkspace {
                s.show_tab(DrawerTab::Files);
            }
            return;
        }
    }
    match action {
        Pending::Tab(idx) => s.remove_tab(idx),
        Pending::Window => {
            finish_window(s);
            tx.close_window()
        }
        Pending::Quit => {
            finish_window(s);
            tx.quit()
        }
        Pending::Switch(root) => s.switch_project(root),
        _ => {}
    }
}
pub(super) fn overlay(s: &DesktopState, p: &Palette) -> El {
    match &s.files.pending {
        Some(Pending::Menu) => return menu(s, p),
        Some(Pending::Edit(op)) => return edit_dialog(s, p, op, &s.files.input),
        Some(Pending::Delete(path)) => return delete_dialog(s, p, path),
        _ => {}
    }
    let mut names = s
        .tabs
        .iter()
        .enumerate()
        .filter(|(i, t)| {
            t.doc.is_dirty() && !matches!(s.files.pending,Some(Pending::Tab(idx)) if idx!=*i)
        })
        .map(|(_, t)| t.path.display().to_string())
        .collect::<Vec<_>>();
    if matches!(s.files.pending, Some(Pending::Window | Pending::Quit))
        && !s.hosts.parked.is_empty()
    {
        names.clear();
        for w in std::iter::once(s).chain(&s.hosts.parked) {
            let host = w
                .remote
                .as_ref()
                .map_or_else(|| w.host(), |target| s.hosts.alias(target));
            for tab in w.tabs.iter().filter(|t| t.doc.is_dirty()) {
                names.push(format!(
                    "{} · {} · {}",
                    host,
                    w.workspace_root_str(),
                    tab.path.display()
                ));
            }
        }
    }
    let label = if names.len() > 1 {
        s.tr("全部保存", "Save all")
    } else {
        s.tr("保存", "Save")
    };
    let actions = row()
        .w_full()
        .center_y()
        .gap(10.)
        .child(
            button(p, "dirty-discard", s.tr("放弃更改", "Discard"))
                .on_press(|s: &mut DesktopState, tx: &mut Tx| finish(s, false, tx)),
        )
        .child(el().grow(1.))
        .child(button(p, "dirty-cancel", s.tr("取消", "Cancel")).on_press(cancel))
        .child(
            primary(p, label)
                .key("dirty-save")
                .on_press(|s: &mut DesktopState, tx: &mut Tx| finish(s, true, tx)),
        );
    dialog(
        p,
        col()
            .w_full()
            .gap(12.)
            .child(small(
                s.tr("要保存这些改动吗？", "Save changes?"),
                p.fg_primary,
            ))
            .child(
                scroll_column("dirty-list")
                    .grow(0.)
                    .h((names.len() as f32 * 32.).min(180.))
                    .child(hint(names.join("\n"), p.fg_secondary).wrap()),
            )
            .child(actions),
    )
}
fn dialog(p: &Palette, body: El) -> El {
    modal(p, "file-dialog", body, cancel)
}

pub(super) fn modal(
    p: &Palette,
    key: &'static str,
    body: El,
    close: fn(&mut DesktopState, &mut Tx),
) -> El {
    with_backdrop_blur(
        col()
            .key(key)
            .modal_tx(false, close)
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .center()
            .px(((p.layout.width - 500.) / 2.).max(10.))
            .fill(Color::BLACK.alpha(0.64)),
        p,
        5.,
    )
    .child(
        col()
            .w_full()
            .px(20.)
            .py(20.)
            .radius(18.)
            .border(1., p.border_subtle)
            .fill(p.panel)
            .shadow(24., 64., Color::BLACK.alpha(0.5))
            .child(body),
    )
}
pub(super) fn button(p: &Palette, key: &str, name: &str) -> El {
    el().key(key.to_string())
        .label(name.to_string())
        .h(30.)
        .px(12.)
        .radius(8.)
        .center()
        .hover_fill(p.hover)
        .child(small(name, p.fg_primary))
}

pub(super) fn stamp(path: &Path) -> Option<(std::time::SystemTime, u64)> {
    let meta = path.metadata().ok()?;
    Some((meta.modified().ok()?, meta.len()))
}
pub(super) fn poll(s: &mut DesktopState, tx: &mut Tx) -> bool {
    let Some(tab) = s.active_tab_ref() else {
        return false;
    };
    if tab.remote_rel_path.is_some() || tab.doc.disk_sha256().is_empty() {
        return false;
    }
    tx.wake_after(Duration::from_millis(750));
    if s.files
        .checked
        .is_some_and(|t| t.elapsed() < Duration::from_millis(750))
    {
        return false;
    }
    let changed = stamp(&tab.path) != tab.disk_stamp;
    s.files.checked = Some(Instant::now());
    if changed {
        s.poll_external_clean_reload();
    }
    changed
}

impl DesktopState {
    pub(super) fn save_all(&mut self) -> bool {
        let active = self.active_tab;
        for idx in 0..self.tabs.len() {
            if !self.tabs[idx].doc.is_dirty() {
                continue;
            }
            self.active_tab = idx;
            self.save_active(false);
            if self.tabs[idx].doc.is_dirty() && self.tabs[idx].saving.is_none() {
                return false;
            }
        }
        self.active_tab = active;
        self.tabs.iter().all(|t| !t.doc.is_dirty())
    }

    pub(super) fn save_as(&mut self, tx: &mut Tx) {
        let Some(tab) = self.active_tab_ref() else {
            return;
        };
        if tab.remote_rel_path.is_some()
            || !tab.doc.is_stream_done()
            || tab.doc.stream_error().is_some()
        {
            self.status_notice = "只能另存已完整加载的本地文件".into();
            return;
        }
        let id = tab.id;
        let opts = FileDialogOptions {
            directory: tab.path.parent().map(Path::to_path_buf),
            file_name: Some(tab.title.clone()),
            ..Default::default()
        };
        tx.save_file(opts, move |s: &mut DesktopState, result, _| match result {
            Ok(Some(dest)) => s.save_copy(id, dest),
            Err(err) => s.status_notice = err.to_string(),
            Ok(None) => {}
        });
    }
    fn save_copy(&mut self, id: u64, dest: PathBuf) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let dest = dest.canonicalize().unwrap_or(dest);
        if self.tabs.iter().any(|t| t.path == dest) {
            self.status_notice = "目标文件已打开，请换个文件名".into();
            return;
        }
        let _permit = match self.local_write(&[&dest]) {
            Ok(permit) => permit,
            Err(e) => {
                self.status_notice = e;
                return;
            }
        };
        let tab = &self.tabs[idx];
        // 系统保存对话框会确认替换已有文件，写入时仍要核对版本。
        let base = match std::fs::read(&dest) {
            Ok(bytes) => harnix_editor::compute_sha256_hex(&bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                self.status_notice = e.to_string();
                return;
            }
        };
        match LocalDiskBackend.save_atomic(
            &dest,
            &tab.doc.export_string(),
            tab.doc.encoding(),
            tab.doc.line_ending(),
            Some(&base),
            false,
        ) {
            Ok(sha) => {
                self.tabs[idx].doc.mark_saved(sha);
                self.retarget(idx, dest);
                self.active_tab = idx;
                self.sync_active_tab_to_lsp("open");
                if let Some(tree) = &mut self.workspace_tree {
                    let _ = tree.rebuild();
                }
                self.status_notice = format!("已另存为 {}", self.tabs[idx].path.display());
                self.checkpoint(false);
            }
            Err(e) => self.status_notice = format!("另存失败，原文件未变更。{e}"),
        }
    }
    fn retarget(&mut self, idx: usize, dest: PathBuf) {
        self.close_lsp_path(&self.tabs[idx].path.clone());
        let tab = &mut self.tabs[idx];
        tab.title = dest
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        tab.path = dest;
        tab.disk_stamp = stamp(&tab.path);
        tab.highlighter = SyntaxHighlighter::new(LanguageId::from_path(&tab.path));
        tab.cached_markdown = None;
        tab.markdown_preview = false;
        tab.id = next_id();
        tab.sync_derived();
        if let Some(conflict) = &mut self.conflict_prompt
            && conflict.tab_idx == idx
        {
            if tab.doc.is_dirty() {
                conflict.path = tab.path.clone();
                conflict.preview = None;
            } else {
                self.conflict_prompt = None;
            }
        }
    }
}

pub(super) fn next_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone)]
pub(super) enum Op {
    NewFile,
    NewDirectory,
    Move(PathBuf),
}
impl Op {
    fn title(&self, s: &DesktopState) -> &'static str {
        match self {
            Self::NewFile => s.tr("新建文件", "New file"),
            Self::NewDirectory => s.tr("新建文件夹", "New folder"),
            Self::Move(_) => s.tr("重命名或移动", "Rename or move"),
        }
    }
}
pub(super) fn drop_files(s: &mut DesktopState, paths: &[PathBuf], tx: &mut Tx) {
    if s.files.pending.is_some() || s.dialog.is_some() {
        return;
    }
    s.blur_text_inputs(Some(tx));
    if let Some(root) = paths.iter().find(|p| p.is_dir()) {
        s.open_project(root.clone());
        return;
    }
    if s.center_mode == CenterMode::Agent {
        let (images, others): (Vec<PathBuf>, Vec<PathBuf>) = paths
            .iter()
            .filter(|p| p.is_file())
            .cloned()
            .partition(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_ascii_lowercase())
                    .is_some_and(|e| matches!(e.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp"))
            });
        if !images.is_empty() {
            s.attach_workspace_image_paths(images);
            if others.is_empty() {
                return;
            }
            if !s.snapshot.is_remote {
                for path in others {
                    s.open_file(&path);
                }
            }
            return;
        }
    }
    if s.snapshot.is_remote {
        s.status_notice = "请先打开本地项目，或用传输面板上传文件".into();
        return;
    }
    for path in paths.iter().filter(|p| p.is_file()) {
        s.open_file(path);
    }
}
pub(super) fn command(s: &mut DesktopState, cmd: &str, tx: &mut Tx) {
    s.blur_text_inputs(Some(tx));
    s.files.error.clear();
    let options = FileDialogOptions {
        directory: Some(s.workspace_root.clone()),
        ..Default::default()
    };
    match cmd {
        "file.menu" => s.files.pending = Some(Pending::Menu),
        "file.open" => tx.open_files(options, |s: &mut DesktopState, result, tx| match result {
            Ok(Some(paths)) => drop_files(s, &paths, tx),
            Err(e) => s.status_notice = e.to_string(),
            _ => {}
        }),
        "file.open_folder" => {
            tx.open_folder(options, |s: &mut DesktopState, result, _| match result {
                Ok(Some(path)) => s.open_project(path),
                Err(e) => s.status_notice = e.to_string(),
                _ => {}
            })
        }
        _ => {
            if !s.writer() {
                s.readonly_notice();
                return;
            }
            if s.workspace_tree.is_none() || s.snapshot.is_remote {
                s.status_notice = "请先打开本地项目".into();
                return;
            }
            let op = match cmd {
                "file.new" => Op::NewFile,
                "file.new_dir" => Op::NewDirectory,
                _ => {
                    let Some(path) = s
                        .files
                        .directory
                        .clone()
                        .or_else(|| s.active_tab_ref().map(|t| t.path.clone()))
                    else {
                        s.status_notice = "请先选择文件或目录".into();
                        return;
                    };
                    if cmd == "file.delete" {
                        s.files.pending = Some(Pending::Delete(path));
                        return;
                    }
                    Op::Move(path)
                }
            };
            s.files.input = TextEdit::new("");
            s.files.pending = Some(Pending::Edit(op));
            tx.focus("project-path", true);
        }
    }
}
pub(super) fn key(s: &mut DesktopState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        cancel(s, tx);
        return true;
    }
    if matches!(s.files.pending, Some(Pending::Edit(..))) {
        if ev.key != Key::Enter {
            return false;
        }
        submit(s, tx);
    }
    true
}

fn submit(s: &mut DesktopState, tx: &mut Tx) {
    let result = match &s.files.pending {
        Some(Pending::Edit(op)) => s.apply_project_op(op.clone(), s.files.input.text.clone()),
        Some(Pending::Delete(path)) => s.delete_path(path.clone()),
        _ => return,
    };
    match result {
        Ok(()) => {
            cancel(s, tx);
            s.show_tab(DrawerTab::Files);
            s.checkpoint(false);
        }
        Err(err) => s.files.error = err.to_string(),
    }
}

impl DesktopState {
    fn open_project(&mut self, path: PathBuf) {
        if self.remote.is_some() {
            self.switch_workspace(None);
        }
        if self.agent_running {
            self.status_notice = "请先停止当前任务再切换项目".into();
            return;
        }
        let root = match path.canonicalize() {
            Ok(p) if p.is_dir() => p,
            _ => {
                self.status_notice = format!("无法打开目录 {}", path.display());
                return;
            }
        };
        if !self.snapshot.is_remote && self.workspace_tree.is_some() && self.workspace_root == root
        {
            self.show_tab(DrawerTab::Files);
            return;
        }
        if self.tabs.iter().any(|t| t.doc.is_dirty()) {
            self.files.pending = Some(Pending::Switch(root));
        } else {
            self.switch_project(root);
        }
    }

    fn switch_project(&mut self, root: PathBuf) {
        let tree = match WorkspaceTree::open(root.clone()) {
            Ok(tree) => tree,
            Err(e) => {
                self.status_notice = e.to_string();
                return;
            }
        };
        let client = self
            .workspace_start
            .clone()
            .map(|(dir, bin)| DaemonClientHandle::start(dir, bin));
        let mut next = Self::new(
            AppMode::FullWorkspace,
            Some(tree),
            client,
            false,
            Instant::now(),
        );
        next.workspace_start = self.workspace_start.clone();
        next.hosts = std::mem::take(&mut self.hosts);
        next.locale = self.locale;
        next.theme_kind = self.theme_kind;
        next.files.recent = std::mem::take(&mut self.files.recent);
        if self.workspace_tree.is_some() && !self.snapshot.is_remote {
            next.files.recent.insert(0, self.workspace_root.clone());
        }
        next.files.recent.retain(|path| path != &root);
        next.files.recent.truncate(8);
        next.show_tab(DrawerTab::Files);
        if let Some(dir) = self.recovery.as_ref().map(|r| r.dir.clone()) {
            self.finish_recovery();
            next.enable_recovery(&dir);
            next.checkpoint(false);
        }
        *self = next;
    }

    fn checked_path(&self, relative: &Path) -> std::io::Result<PathBuf> {
        use std::path::Component;
        let fail = || std::io::Error::other("请输入项目内的相对路径，不能经过符号链接");
        if self.snapshot.is_remote
            || self.workspace_tree.is_none()
            || relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(fail());
        }
        let path = self.workspace_root.join(relative);
        let parent = path.parent().ok_or_else(fail)?;
        if parent.canonicalize()? != parent || path.is_symlink() {
            return Err(fail());
        }
        Ok(path)
    }
    fn check_source(&self, path: &Path) -> std::io::Result<()> {
        let rel = path
            .strip_prefix(&self.workspace_root)
            .map_err(std::io::Error::other)?;
        self.checked_path(rel)?;
        Ok(())
    }
    fn apply_project_op(&mut self, op: Op, name: String) -> std::io::Result<()> {
        use std::{fs, io};
        let dest = self.checked_path(Path::new(&name))?;
        if dest.try_exists()? || self.tabs.iter().any(|t| t.path.starts_with(&dest)) {
            return Err(io::Error::other("目标已存在或已打开，请换个名字"));
        }
        let mut paths = vec![dest.as_path()];
        if let Op::Move(src) = &op {
            paths.push(src.as_path());
        }
        let _permit = self.local_write(&paths).map_err(io::Error::other)?;
        match op {
            Op::NewFile => {
                fs::File::create_new(&dest)?;
                self.open_file(&dest);
            }
            Op::NewDirectory => {
                fs::create_dir(&dest)?;
            }
            Op::Move(src) => {
                self.check_source(&src)?;
                let directory = src.is_dir();
                move_exclusive(&src, &dest)?;
                for idx in 0..self.tabs.len() {
                    if let Ok(rel) = self.tabs[idx].path.strip_prefix(&src) {
                        let path = if rel.as_os_str().is_empty() {
                            dest.clone()
                        } else {
                            dest.join(rel)
                        };
                        self.retarget(idx, path);
                    }
                }
                self.files.directory = directory.then_some(dest.clone());
                self.sync_active_tab_to_lsp("open");
            }
        }
        if let Some(tree) = &mut self.workspace_tree {
            tree.reveal(&dest)?;
        }
        Ok(())
    }
    fn delete_path(&mut self, path: PathBuf) -> std::io::Result<()> {
        self.check_source(&path)?;
        let _permit = self.local_write(&[&path]).map_err(std::io::Error::other)?;
        if self.tabs.iter().any(|t| {
            t.path.starts_with(&path) && (t.doc.is_dirty() || t.disk_stamp != stamp(&t.path))
        }) {
            return Err(std::io::Error::other(
                "文件有未保存或外部改动，请先处理再删除",
            ));
        }
        if path.is_dir() {
            std::fs::remove_dir(&path)?;
        } else {
            std::fs::remove_file(&path)?;
        }
        for i in (0..self.tabs.len()).rev() {
            if self.tabs[i].path.starts_with(&path) {
                self.remove_tab(i);
            }
        }
        self.files.directory = None;
        if let Some(tree) = &mut self.workspace_tree {
            tree.rebuild()?;
        }
        Ok(())
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn move_exclusive(src: &Path, dst: &Path) -> std::io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    Ok(renameat_with(CWD, src, CWD, dst, RenameFlags::NOREPLACE)?)
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn move_exclusive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::rename(src, dst)
}

fn menu(s: &DesktopState, p: &Palette) -> El {
    let mut body = col().w_full().gap(4.).child(small(
        s.tr("文件与项目", "Files and projects"),
        p.fg_secondary,
    ));
    for (cmd, label, enabled) in [
        (
            "file.open",
            s.tr("打开文件…", "Open files…"),
            !s.snapshot.is_remote,
        ),
        (
            "file.open_folder",
            s.tr("打开文件夹…", "Open folder…"),
            true,
        ),
        (
            "file.save_all",
            s.tr("全部保存", "Save all"),
            !s.tabs.is_empty(),
        ),
        (
            "file.save_as",
            s.tr("另存为…", "Save as…"),
            !s.tabs.is_empty() && !s.snapshot.is_remote,
        ),
        (
            "file.new",
            s.tr("新建文件", "New file"),
            s.workspace_tree.is_some(),
        ),
        (
            "file.new_dir",
            s.tr("新建文件夹", "New folder"),
            s.workspace_tree.is_some(),
        ),
        (
            "file.move",
            s.tr("重命名或移动…", "Rename or move…"),
            s.workspace_tree.is_some(),
        ),
        (
            "file.delete",
            s.tr("删除文件或空目录…", "Delete file or empty folder…"),
            s.workspace_tree.is_some(),
        ),
    ] {
        if enabled {
            body = body.child(button(p, cmd, label).w_full().on_press(
                move |s: &mut DesktopState, tx: &mut Tx| {
                    s.files.pending = None;
                    s.execute_command(cmd, Some(tx));
                },
            ));
        }
    }
    if !s.files.recent.is_empty() {
        body = body
            .child(line(p))
            .child(hint(s.tr("最近项目", "Recent projects"), p.fg_muted));
        for (i, path) in s.files.recent.iter().take(5).enumerate() {
            let root = path.clone();
            body = body.child(
                button(p, &format!("recent-{i}"), &path.display().to_string())
                    .w_full()
                    .clip_x()
                    .on_press(move |s: &mut DesktopState| {
                        s.files.pending = None;
                        s.open_project(root.clone());
                    }),
            );
        }
    }
    dialog(
        p,
        body.child(button(p, "file-cancel", s.tr("取消", "Cancel")).on_press(cancel)),
    )
}
fn edit_dialog(s: &DesktopState, p: &Palette, op: &Op, input: &TextEdit) -> El {
    let mut body = col()
        .w_full()
        .gap(9.)
        .child(small(op.title(s), p.fg_primary));
    if let Op::Move(src) = op {
        body = body.child(hint(src.display().to_string(), p.fg_secondary).wrap());
    }
    body = body
        .child(hint(s.workspace_root.display().to_string(), p.fg_muted).wrap())
        .child(
            row()
                .h(36.)
                .w_full()
                .px(10.)
                .radius(10.)
                .border(1., p.border_subtle)
                .fill(p.canvas)
                .child(
                    single_line_field(
                        input,
                        ui_text(13., 400., 20.),
                        "project-path",
                        s.tr(
                            "相对项目根目录的路径，如 src/main.rs",
                            "Path from project root, e.g. src/main.rs",
                        ),
                        p,
                        |s| &mut s.files.input,
                    )
                    .on_input_key(key),
                ),
        );
    dialog(
        p,
        body.child(hint(&s.files.error, p.advisor).wrap()).child(
            row()
                .w_full()
                .gap(8.)
                .child(el().grow(1.))
                .child(button(p, "path-cancel", s.tr("取消", "Cancel")).on_press(cancel))
                .child(
                    primary(p, s.tr("确定", "OK"))
                        .key("path-submit")
                        .on_press(submit),
                ),
        ),
    )
}
fn delete_dialog(s: &DesktopState, p: &Palette, path: &Path) -> El {
    dialog(
        p,
        col()
            .w_full()
            .gap(12.)
            .child(small(
                s.tr(
                    "永久删除这个文件或空目录？",
                    "Permanently delete this file or empty folder?",
                ),
                p.fg_primary,
            ))
            .child(hint(path.display().to_string(), p.fg_secondary).wrap())
            .child(hint(&s.files.error, p.advisor).wrap())
            .child(
                row()
                    .w_full()
                    .gap(8.)
                    .child(el().grow(1.))
                    .child(button(p, "delete-cancel", s.tr("取消", "Cancel")).on_press(cancel))
                    .child(
                        primary(p, s.tr("删除", "Delete"))
                            .key("confirm-delete")
                            .on_press(submit),
                    ),
            ),
    )
}
