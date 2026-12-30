//! 声明式插件 UI 桌面端状态管理与 `rune` 原生渲染器（5 槽位、14 原语、语义色、IME 保护与防抖）。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

use harnix_plugin::ui::{
    DiffLineKind, SemanticTone, StackDirection, UI_SEARCH_DEBOUNCE_MS, UiAction, UiButtonAction,
    UiFaultInfo, UiNode, UiPrimitive, UiSlot, UiTreeItem, UiViewIdentity, UiViewPatch,
    UiViewSnapshot, apply_patch, parse_patch_json, parse_snapshot_json, validate_button_action,
    validate_snapshot,
};
use harnix_protocol::{PluginUiActionReq, PluginUiSnapshotReq};

use super::*;
use crate::client::plugins::PluginRequest;
use std::sync::atomic::{AtomicU64, Ordering};

static PUI_REQ_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_ui_request_id() -> String {
    let seq = PUI_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut rand = [0u8; 4];
    let _ = getrandom::fill(&mut rand);
    format!(
        "pui-{seq}-{:02x}{:02x}{:02x}{:02x}",
        rand[0], rand[1], rand[2], rand[3]
    )
}

/// 允许插件按钮触发的无害客户端内置命令白名单。
const ALLOWED_PLUGIN_CLIENT_COMMANDS: &[&str] = &[
    "view.toggle_drawer",
    "view.toggle_sidebar",
    "view.open_global_search",
    "view.open_launcher",
];

type ViewKey = (String, String);
type InputKey = (String, String, String);

#[derive(Default)]
pub(super) struct PluginInput {
    pub(super) edit: TextEdit,
    server_value: String,
    search: bool,
    last_edit: String,
    pending_since: Option<Instant>,
}

/// 桌面端持有的声明式插件 UI 状态。
#[derive(Default)]
pub(super) struct PluginViewStore {
    pub(super) shared: BTreeMap<ViewKey, UiViewSnapshot>,
    pub(super) private_modals: BTreeMap<ViewKey, UiViewSnapshot>,
    pub(super) private_toasts: Vec<UiViewSnapshot>,
    pub(super) inputs: HashMap<InputKey, PluginInput>,
    pub(super) collapsed_sections: HashMap<String, bool>,
    pub(super) needs_resync: BTreeSet<ViewKey>,
    pub(super) last_copied_text: Option<String>,
    pub(super) last_opened_file: Option<(String, Option<u32>)>,
}

impl PluginViewStore {
    /// 应用全量快照（先校验合法性；刷新期间保护正在输入法组词的输入框）。
    pub(super) fn apply_snapshot(&mut self, snap: UiViewSnapshot) -> bool {
        if validate_snapshot(&snap).is_err() {
            return false;
        }
        let key = (
            snap.identity.plugin_id.clone(),
            snap.identity.view_id.clone(),
        );
        let current = match snap.slot {
            UiSlot::ModalForm => self.private_modals.get(&key),
            UiSlot::Toast => self
                .private_toasts
                .iter()
                .find(|t| t.identity.plugin_id == key.0 && t.identity.view_id == key.1),
            _ => self.shared.get(&key),
        };
        if let Some(prev) = current
            && (prev.identity.generation > snap.identity.generation
                || (prev.identity.matches_target(&snap.identity)
                    && prev.identity.revision > snap.identity.revision))
        {
            return false;
        }
        if current.is_some_and(|prev| !prev.identity.matches_target(&snap.identity)) {
            self.inputs
                .retain(|(p, v, _), _| p != &key.0 || v != &key.1);
        }
        self.sync_inputs(&key, &snap.root);
        self.needs_resync.remove(&key);
        match snap.slot {
            UiSlot::ModalForm => {
                self.private_modals.insert(key, snap);
            }
            UiSlot::Toast => {
                self.private_toasts
                    .retain(|t| t.identity.plugin_id != key.0 || t.identity.view_id != key.1);
                self.private_toasts.push(snap);
            }
            _ => {
                self.shared.insert(key, snap);
            }
        }
        true
    }

    /// 应用增量补丁；若出现缺口、乱序或实例不匹配则标记 `needs_resync` 并返回 `false`。
    pub(super) fn apply_patch(&mut self, patch: UiViewPatch) -> bool {
        let key = (
            patch.identity.plugin_id.clone(),
            patch.identity.view_id.clone(),
        );
        let Some(current) = self.shared.get(&key) else {
            self.needs_resync.insert(key);
            return false;
        };
        match apply_patch(current, &patch) {
            Ok(next) => {
                self.sync_inputs(&key, &next.root);
                self.shared.insert(key.clone(), next);
                self.needs_resync.remove(&key);
                true
            }
            Err(_) => {
                self.needs_resync.insert(key);
                false
            }
        }
    }

    fn sync_inputs(&mut self, key: &ViewKey, node: &UiNode) {
        let mut names = BTreeSet::new();
        self.sync_inputs_from_node(key, node, &mut names);
        self.inputs
            .retain(|(p, v, name), _| p != &key.0 || v != &key.1 || names.contains(name));
    }

    fn sync_inputs_from_node(
        &mut self,
        key: &ViewKey,
        node: &UiNode,
        names: &mut BTreeSet<String>,
    ) {
        if !node.visible {
            return;
        }
        match &node.primitive {
            UiPrimitive::Input {
                name,
                value,
                search_debounce,
                disabled: false,
                ..
            } => {
                names.insert(name.clone());
                let field = self
                    .inputs
                    .entry((key.0.clone(), key.1.clone(), name.clone()))
                    .or_default();
                field.search = *search_debounce;
                // 只在服务端确实改值时替换控件，保留未提交的表单、选区和输入法组词。
                if !field.edit.is_composing()
                    && field.pending_since.is_none()
                    && field.edit.text == field.last_edit
                    && field.server_value != *value
                {
                    if field.edit.text != *value {
                        field.edit = TextEdit::new(value);
                    }
                    field.last_edit.clone_from(value);
                    field.server_value.clone_from(value);
                }
            }
            UiPrimitive::Stack { children, .. }
            | UiPrimitive::Scroll { children, .. }
            | UiPrimitive::Card { children, .. }
            | UiPrimitive::Section { children, .. } => {
                for child in children {
                    self.sync_inputs_from_node(key, child, names);
                }
            }
            _ => {}
        }
    }
}

impl DesktopState {
    pub(super) fn poll_plugin_inputs(&mut self, now: Instant) {
        let views = &mut self.plugins.views;
        let mut ready = Vec::new();
        for ((plugin, view, name), field) in &mut views.inputs {
            if field.edit.is_composing() {
                continue;
            }
            if field.edit.text != field.last_edit {
                field.last_edit.clone_from(&field.edit.text);
                field.pending_since = field.search.then_some(now);
            }
            if field.pending_since.is_some_and(|start| {
                now.saturating_duration_since(start) >= Duration::from_millis(UI_SEARCH_DEBOUNCE_MS)
            }) {
                field.pending_since = None;
                let key = (plugin.clone(), view.clone());
                if let Some(snap) = views
                    .shared
                    .get(&key)
                    .or_else(|| views.private_modals.get(&key))
                {
                    ready.push((snap.identity.clone(), name.clone(), field.edit.text.clone()));
                }
            }
        }
        for (identity, name, text) in ready {
            self.send_plugin_ui_action(
                identity,
                "filter".into(),
                BTreeMap::from([(name, text)]),
                vec![],
            );
        }
    }

    pub(super) fn refresh_plugin_views(&self) {
        if !self.snapshot.plugin_ui || !self.snapshot.connected {
            return;
        }
        if let Some(client) = &self.client {
            client.request_plugin(
                self.plugins.epoch,
                PluginRequest::UiSnapshot(PluginUiSnapshotReq {
                    workspace_root: self.plugins.root.clone(),
                    plugin_id: String::new(),
                    view_id: String::new(),
                    known_revision: None,
                }),
            );
        }
    }

    pub(super) fn send_plugin_ui_action(
        &mut self,
        identity: UiViewIdentity,
        action_id: String,
        form_values: BTreeMap<String, String>,
        selected_ids: Vec<String>,
    ) {
        let Some(client) = &self.client else {
            return;
        };
        let req_id = next_ui_request_id();
        let action = UiAction {
            request_id: req_id.clone(),
            identity,
            action_id,
            form_values,
            selected_ids,
            readonly_query: false,
        };
        let Ok(action_json) = serde_json::to_string(&action) else {
            return;
        };
        client.request_plugin(
            self.plugins.epoch,
            PluginRequest::UiAction(PluginUiActionReq {
                workspace_root: self.plugins.root.clone(),
                request_id: req_id,
                action_json,
            }),
        );
    }

    pub(super) fn receive_plugin_ui_snapshot(&mut self, snapshots_json: Vec<String>) {
        let mut seen = BTreeSet::new();
        let views = &mut self.plugins.views;
        for raw in snapshots_json {
            if let Ok(snap) = parse_snapshot_json(&raw)
                && snap.identity.workspace_id == self.plugins.root
            {
                seen.insert((
                    snap.identity.plugin_id.clone(),
                    snap.identity.view_id.clone(),
                ));
                views.apply_snapshot(snap);
            }
        }
        views.shared.retain(|key, _| seen.contains(key));
        views.private_modals.retain(|key, _| seen.contains(key));
        views
            .private_toasts
            .retain(|t| seen.contains(&(t.identity.plugin_id.clone(), t.identity.view_id.clone())));
        views.needs_resync.retain(|key| seen.contains(key));
        views
            .inputs
            .retain(|(p, v, _), _| seen.contains(&(p.clone(), v.clone())));
        if !self.plugins.restored_view_inputs.is_empty() {
            for ((p, v, name), input) in &mut views.inputs {
                let key = format!("{p}:{v}:{name}");
                if let Some(saved) = self.plugins.restored_view_inputs.remove(&key)
                    && input.edit.text.is_empty()
                {
                    input.edit = TextEdit::new(saved);
                }
            }
        }
        // 首次拿到 SVN 插件占位快照（revision == 1）时自动触发一次只读刷新，按实例代次去重避免循环。
        let auto_refresh = self.svn_plugin_view().and_then(|snap| {
            let key = (snap.identity.instance_id.clone(), snap.identity.generation);
            if snap.identity.revision == 1
                && self.can_edit()
                && (self.svn_panel.detected || self.remote.is_some())
                && self.svn_panel.auto_refreshed_instance.as_ref() != Some(&key)
            {
                Some((key, snap.identity.clone()))
            } else {
                None
            }
        });
        if let Some((key, identity)) = auto_refresh {
            self.svn_panel.auto_refreshed_instance = Some(key);
            self.send_plugin_ui_action(identity, "refresh".into(), BTreeMap::new(), Vec::new());
        }
    }

    pub(super) fn receive_plugin_ui_action(
        &mut self,
        patch_json: &str,
        snapshot_json: &str,
        private_modal_json: &str,
        private_toast_json: &str,
        client_effect_json: &str,
    ) {
        let mut applied_patch = false;
        if !patch_json.is_empty()
            && let Ok(patch) = parse_patch_json(patch_json)
        {
            if self.plugins.views.apply_patch(patch) {
                applied_patch = true;
            } else {
                self.refresh_plugin_views();
            }
        }
        if !applied_patch
            && !snapshot_json.is_empty()
            && let Ok(snap) = parse_snapshot_json(snapshot_json)
            && snap.identity.workspace_id == self.plugins.root
        {
            self.plugins.views.apply_snapshot(snap);
        }
        if !private_modal_json.is_empty()
            && let Ok(modal) = parse_snapshot_json(private_modal_json)
            && modal.slot == UiSlot::ModalForm
            && modal.identity.workspace_id == self.plugins.root
        {
            self.plugins.views.apply_snapshot(modal);
        }
        if !private_toast_json.is_empty()
            && let Ok(toast) = parse_snapshot_json(private_toast_json)
            && toast.slot == UiSlot::Toast
            && toast.identity.workspace_id == self.plugins.root
        {
            self.plugins.views.apply_snapshot(toast);
        }
        if !client_effect_json.is_empty()
            && let Ok(effect) = serde_json::from_str::<UiButtonAction>(client_effect_json)
        {
            self.handle_plugin_client_effect(effect);
        }
    }

    pub(super) fn handle_plugin_client_effect(&mut self, effect: UiButtonAction) {
        if validate_button_action(&effect).is_err() {
            self.status_notice = self
                .tr("已拦截不安全的插件动作", "Blocked unsafe plugin action")
                .into();
            return;
        }
        match effect {
            UiButtonAction::Emit => {}
            UiButtonAction::OpenFile { path, line } => {
                self.plugins.views.last_opened_file = Some((path.clone(), line));
                if self.remote.is_none() {
                    let root = self.workspace_root.canonicalize();
                    let file = self.workspace_root.join(&path).canonicalize();
                    if !matches!((root, file), (Ok(root), Ok(file)) if file.starts_with(&root) && file.is_file())
                    {
                        self.status_notice = self
                            .tr(
                                "插件只能打开工作区内的文件",
                                "Plugin can only open workspace files",
                            )
                            .into();
                        return;
                    }
                }
                self.jump_to_file_location(&path, line.unwrap_or(1).saturating_sub(1), 0, None);
            }
            UiButtonAction::CopyText { text } => {
                self.plugins.views.last_copied_text = Some(text);
                self.status_notice = self.tr("已复制插件文本", "Copied plugin text").into();
            }
            UiButtonAction::SendToAgent { prompt } => {
                self.agent_prompt_input = TextEdit::new(&prompt);
                self.status_notice = self
                    .tr("已填入 Agent 草稿框", "Inserted into Agent draft")
                    .into();
            }
            UiButtonAction::RunCommand { command } => {
                if ALLOWED_PLUGIN_CLIENT_COMMANDS.contains(&command.as_str()) {
                    self.execute_command(&command, None);
                } else {
                    self.status_notice = format!("已拒绝未授权命令：{command}");
                }
            }
        }
    }
}

fn tone_color(tone: SemanticTone, p: &Palette) -> Color {
    match tone {
        SemanticTone::Primary => p.fg_primary,
        SemanticTone::Muted => p.fg_muted,
        SemanticTone::Accent => p.accent,
        SemanticTone::Success => p.safe,
        SemanticTone::Warning => p.advisor,
        SemanticTone::Danger => p.danger,
        SemanticTone::Mono => p.fg_secondary,
    }
}

fn render_fault_card(identity: &UiViewIdentity, fault: &UiFaultInfo, p: &Palette) -> El {
    let mut card = col()
        .key(format!(
            "plugin-fault-{}-{}",
            identity.plugin_id, identity.view_id
        ))
        .w_full()
        .px(10.)
        .py(10.)
        .gap(6.)
        .radius(8.)
        .fill(p.elevated)
        .border(1., p.danger)
        .child(
            text(format!("[{}] {}", fault.code, fault.summary))
                .font(ui_text(12., 600., 17.))
                .color(p.danger),
        );
    if !fault.detail.is_empty() {
        card = card.child(
            text(fault.detail.clone())
                .font(ui_text(11., 400., 15.).mono())
                .color(p.fg_muted),
        );
    }
    if fault.can_reload {
        let id = identity.clone();
        card = card.child(
            row()
                .key(format!("plugin-reload-{}", identity.view_id))
                .px(8.)
                .py(4.)
                .radius(6.)
                .fill(p.overlay)
                .hover_fill(p.hover)
                .center_y()
                .on_press(move |s: &mut DesktopState| {
                    s.send_plugin_ui_action(
                        id.clone(),
                        "reload_view".into(),
                        BTreeMap::new(),
                        vec![],
                    );
                })
                .child(
                    text("重新加载")
                        .font(ui_text(11., 500., 15.))
                        .color(p.fg_primary),
                ),
        );
    }
    card
}

fn render_tree_items(
    items: &[UiTreeItem],
    selected_id: Option<&str>,
    depth: usize,
    p: &Palette,
) -> El {
    let mut list = col().w_full().gap(2.);
    for item in items {
        let is_selected = selected_id == Some(item.id.as_str());
        let mut r = row()
            .w_full()
            .pl((depth as f32) * 12. + 4.)
            .pr(6.)
            .py(3.)
            .gap(6.)
            .radius(5.)
            .center_y()
            .fill(if is_selected {
                p.accent_soft
            } else {
                Color::TRANSPARENT
            })
            .child(
                text(item.label.clone())
                    .font(ui_text(12., 400., 16.))
                    .color(tone_color(item.tone, p))
                    .grow(1.)
                    .min_w(0.)
                    .truncate(),
            );
        if let Some(b) = &item.badge {
            r = r.child(
                text(b.clone())
                    .font(ui_text(10., 500., 14.))
                    .color(p.fg_muted),
            );
        }
        list = list.child(r);
        if item.expanded && !item.children.is_empty() {
            list = list.child(render_tree_items(&item.children, selected_id, depth + 1, p));
        }
    }
    list
}

pub(super) fn render_ui_snapshot(s: &DesktopState, snap: &UiViewSnapshot, p: &Palette) -> El {
    if let Some(fault) = &snap.degraded {
        return render_fault_card(&snap.identity, fault, p);
    }
    render_ui_node(s, &snap.identity, &snap.root, p)
}

fn render_ui_node(s: &DesktopState, identity: &UiViewIdentity, node: &UiNode, p: &Palette) -> El {
    if !node.visible {
        return el();
    }
    let node_key = format!(
        "pui-{}-{}-{}",
        identity.plugin_id, identity.view_id, node.key
    );
    match &node.primitive {
        UiPrimitive::Stack {
            direction,
            gap,
            children,
        } => {
            let mut container = match direction {
                StackDirection::Horizontal => row().flex_wrap().center_y(),
                StackDirection::Vertical => col(),
            }
            .key(node_key)
            .w_full()
            .gap(*gap as f32);
            for child in children {
                container = container.child(render_ui_node(s, identity, child, p));
            }
            container
        }
        UiPrimitive::Scroll {
            max_height,
            children,
        } => {
            let mut sc = scroll_column(&node_key).w_full().gap(6.);
            if let Some(h) = max_height {
                sc = sc.h(*h as f32);
            }
            for child in children {
                sc = sc.child(render_ui_node(s, identity, child, p));
            }
            sc
        }
        UiPrimitive::Card {
            title,
            tone,
            children,
        } => {
            let mut card = col()
                .key(node_key)
                .w_full()
                .px(8.)
                .py(8.)
                .gap(6.)
                .radius(8.)
                .fill(p.elevated)
                .border(1., p.border_subtle);
            if let Some(t) = title {
                card = card.child(
                    text(t.clone())
                        .font(ui_text(12., 600., 16.))
                        .color(tone_color(*tone, p)),
                );
            }
            for child in children {
                card = card.child(render_ui_node(s, identity, child, p));
            }
            card
        }
        UiPrimitive::Section {
            title,
            collapsible,
            collapsed,
            children,
        } => {
            let sec_key = format!("{}:{}:{}", identity.plugin_id, identity.view_id, node.key);
            let is_collapsed = s
                .plugins
                .views
                .collapsed_sections
                .get(&sec_key)
                .copied()
                .unwrap_or(*collapsed);
            let mut header = row().w_full().py(3.).gap(6.).center_y();
            if *collapsible {
                let toggle_key = sec_key.clone();
                header = header
                    .hover_fill(p.hover)
                    .on_press(move |st: &mut DesktopState| {
                        let cur = st
                            .plugins
                            .views
                            .collapsed_sections
                            .get(&toggle_key)
                            .copied()
                            .unwrap_or(false);
                        st.plugins
                            .views
                            .collapsed_sections
                            .insert(toggle_key.clone(), !cur);
                    });
            }
            header = header.child(
                text(format!(
                    "{} {title}",
                    if !collapsible {
                        "·"
                    } else if is_collapsed {
                        "▸"
                    } else {
                        "▾"
                    }
                ))
                .font(ui_text(11.5, 600., 16.))
                .color(p.fg_secondary),
            );
            let mut section = col().key(node_key).w_full().gap(4.).child(header);
            if !is_collapsed {
                for child in children {
                    section = section.child(render_ui_node(s, identity, child, p));
                }
            }
            section
        }
        UiPrimitive::Text { value, tone, bold } => {
            let mut font = ui_text(12., if *bold { 600. } else { 400. }, 17.);
            if *tone == SemanticTone::Mono {
                font = font.mono();
            }
            text(value.clone())
                .key(node_key)
                .font(font)
                .color(tone_color(*tone, p))
        }
        UiPrimitive::Badge { label, tone } => row()
            .key(node_key)
            .px(6.)
            .py(2.)
            .radius(999.)
            .fill(p.overlay)
            .border(1., p.border_subtle)
            .center_y()
            .child(
                text(label.clone())
                    .font(ui_text(10.5, 500., 14.))
                    .color(tone_color(*tone, p)),
            ),
        UiPrimitive::Markdown { source } => col()
            .key(node_key)
            .w_full()
            .px(6.)
            .py(6.)
            .radius(6.)
            .fill(p.panel)
            .child(
                text(source.clone())
                    .font(ui_text(12., 400., 18.))
                    .color(p.fg_primary),
            ),
        UiPrimitive::CodeDiff { title, lines } => {
            let mut box_el = col()
                .key(node_key)
                .w_full()
                .px(6.)
                .py(6.)
                .gap(2.)
                .radius(6.)
                .fill(p.panel)
                .border(1., p.border_subtle);
            if let Some(t) = title {
                box_el = box_el.child(
                    text(t.clone())
                        .font(ui_text(11., 600., 15.).mono())
                        .color(p.fg_muted),
                );
            }
            for line in lines {
                let (prefix, color) = match line.kind {
                    DiffLineKind::Added => ("+", p.safe),
                    DiffLineKind::Removed => ("-", p.danger),
                    DiffLineKind::Context => (" ", p.fg_secondary),
                };
                box_el = box_el.child(
                    text(format!("{prefix} {}", line.text))
                        .font(ui_text(11., 400., 16.).mono())
                        .color(color),
                );
            }
            box_el
        }
        UiPrimitive::Tree { items, selected_id } => col()
            .key(node_key)
            .w_full()
            .child(render_tree_items(items, selected_id.as_deref(), 0, p)),
        UiPrimitive::Table {
            columns,
            rows,
            selected_id,
        } => {
            let mut tbl = col()
                .key(node_key)
                .w_full()
                .gap(2.)
                .border(1., p.border_subtle)
                .radius(6.)
                .px(4.)
                .py(4.);
            let mut head = row().w_full().gap(6.).px(4.).py(2.).fill(p.panel);
            for col_def in columns {
                head = head.child(
                    text(col_def.title.clone())
                        .font(ui_text(11., 600., 15.))
                        .color(p.fg_muted)
                        .grow(1.)
                        .min_w(0.)
                        .truncate(),
                );
            }
            tbl = tbl.child(head);
            for r in rows {
                let sel = selected_id.as_deref() == Some(r.id.as_str());
                let mut tr = row().w_full().gap(6.).px(4.).py(3.).fill(if sel {
                    p.accent_soft
                } else {
                    Color::TRANSPARENT
                });
                for cell in &r.cells {
                    tr = tr.child(
                        text(cell.clone())
                            .font(ui_text(11.5, 400., 16.))
                            .color(tone_color(r.tone, p))
                            .grow(1.)
                            .min_w(0.)
                            .truncate(),
                    );
                }
                tbl = tbl.child(tr);
            }
            tbl
        }
        UiPrimitive::Button {
            label,
            action_id,
            tone,
            disabled,
            semantics,
        } => {
            let mut btn = row()
                .key(node_key)
                .px(8.)
                .py(4.)
                .radius(6.)
                .fill(p.overlay)
                .border(1., p.border_subtle)
                .center_y();
            if !disabled {
                let id = identity.clone();
                let act = action_id.clone();
                let sem = semantics.clone();
                btn = btn.hover_fill(p.hover).press_fill(p.press).on_press(
                    move |st: &mut DesktopState| {
                        if !matches!(sem, UiButtonAction::Emit) {
                            st.handle_plugin_client_effect(sem.clone());
                            return;
                        }
                        let mut form_values = BTreeMap::new();
                        let prefix = (id.plugin_id.clone(), id.view_id.clone());
                        for ((pid, vid, name), field) in &st.plugins.views.inputs {
                            if pid == &prefix.0 && vid == &prefix.1 {
                                form_values.insert(name.clone(), field.edit.text.clone());
                            }
                        }
                        st.send_plugin_ui_action(id.clone(), act.clone(), form_values, vec![]);
                    },
                );
            }
            btn.child(
                text(label.clone())
                    .font(ui_text(11.5, 500., 15.))
                    .color(if *disabled {
                        p.fg_muted
                    } else {
                        tone_color(*tone, p)
                    }),
            )
        }
        UiPrimitive::Input {
            name,
            value,
            placeholder,
            disabled,
            ..
        } => {
            let ik = (
                identity.plugin_id.clone(),
                identity.view_id.clone(),
                name.clone(),
            );
            let mut frame = row()
                .w_full()
                .h(30.)
                .px(8.)
                .center_y()
                .radius(6.)
                .fill(p.panel)
                .border(1., p.border_subtle);
            let style = ui_text(12., 400., 16.);
            if !disabled && let Some(field) = s.plugins.views.inputs.get(&ik) {
                frame = frame.child(single_line_field(
                    &field.edit,
                    style,
                    node_key,
                    placeholder,
                    p,
                    move |s| &mut s.plugins.views.inputs.entry(ik.clone()).or_default().edit,
                ));
            } else {
                let display = if value.is_empty() { placeholder } else { value };
                frame = frame.key(node_key).child(
                    text(display.clone())
                        .font(style)
                        .color(p.fg_muted)
                        .truncate(),
                );
            }
            frame
        }
        UiPrimitive::Toggle {
            name,
            label,
            checked,
            disabled,
        } => {
            let mut r = row().key(node_key).gap(6.).py(2.).center_y();
            if !disabled {
                let id = identity.clone();
                let field = name.clone();
                let next = !checked;
                r = r
                    .hover_fill(p.hover)
                    .on_press(move |st: &mut DesktopState| {
                        let mut vals = BTreeMap::new();
                        vals.insert(field.clone(), next.to_string());
                        st.send_plugin_ui_action(id.clone(), "toggle_flag".into(), vals, vec![]);
                    });
            }
            r.child(
                text(if *checked { "☑" } else { "☐" })
                    .font(ui_text(12., 400., 16.))
                    .color(if *checked { p.accent } else { p.fg_muted }),
            )
            .child(
                text(label.clone())
                    .font(ui_text(12., 400., 16.))
                    .color(if *disabled { p.fg_muted } else { p.fg_primary }),
            )
        }
        UiPrimitive::Select {
            name,
            label,
            value,
            options,
            disabled,
        } => {
            let mut r = row().key(node_key).w_full().gap(6.).flex_wrap().center_y();
            r = r.child(
                text(format!("{label}:"))
                    .font(ui_text(11.5, 500., 16.))
                    .color(p.fg_muted),
            );
            for opt in options {
                let active = opt.value == *value;
                let mut chip = row()
                    .px(6.)
                    .py(2.)
                    .radius(5.)
                    .fill(if active { p.accent_soft } else { p.panel })
                    .border(1., if active { p.accent } else { p.border_subtle });
                if !disabled {
                    let id = identity.clone();
                    let field = name.clone();
                    let val = opt.value.clone();
                    chip = chip
                        .hover_fill(p.hover)
                        .on_press(move |st: &mut DesktopState| {
                            let mut vals = BTreeMap::new();
                            vals.insert(field.clone(), val.clone());
                            st.send_plugin_ui_action(
                                id.clone(),
                                "select_mode".into(),
                                vals,
                                vec![],
                            );
                        });
                }
                r = r.child(
                    chip.child(
                        text(opt.label.clone())
                            .font(ui_text(11., 400., 15.))
                            .color(if active { p.accent } else { p.fg_secondary }),
                    ),
                );
            }
            r
        }
    }
}

/// 槽位 1：右侧抽屉插件面板区域（无视图时返回 `None`，零侵入原有布局）。
pub(super) fn build_plugin_drawer_panels(s: &DesktopState, p: &Palette) -> Option<El> {
    let panels: Vec<_> = s
        .plugins
        .views
        .shared
        .values()
        .filter(|v| v.slot == UiSlot::DrawerTab)
        .collect();
    if panels.is_empty() {
        return None;
    }
    let mut wrap = col()
        .key("plugin-drawer-slots")
        .w_full()
        .gap(8.)
        .px(12.)
        .py(8.);
    for snap in panels {
        wrap = wrap.child(
            col()
                .w_full()
                .gap(4.)
                .child(
                    text(snap.title.clone())
                        .font(ui_text(11.5, 600., 16.))
                        .color(p.fg_secondary),
                )
                .child(render_ui_snapshot(s, snap, p)),
        );
    }
    Some(wrap)
}

/// 槽位 2：左侧栏插件折叠区（无视图时返回 `None`）。
pub(super) fn build_plugin_sidebar_sections(s: &DesktopState, p: &Palette) -> Option<El> {
    let sections: Vec<_> = s
        .plugins
        .views
        .shared
        .values()
        .filter(|v| v.slot == UiSlot::SidebarSection)
        .collect();
    if sections.is_empty() {
        return None;
    }
    let mut wrap = col()
        .key("plugin-sidebar-slots")
        .w_full()
        .gap(6.)
        .px(8.)
        .py(6.);
    for snap in sections {
        wrap = wrap.child(
            col()
                .w_full()
                .px(6.)
                .py(6.)
                .gap(4.)
                .radius(7.)
                .fill(p.panel)
                .child(
                    text(snap.title.clone())
                        .font(ui_text(11., 600., 15.))
                        .color(p.fg_muted),
                )
                .child(render_ui_snapshot(s, snap, p)),
        );
    }
    Some(wrap)
}

/// 槽位 3：底部状态栏插件状态项（无视图时返回 `None`）。
pub(super) fn build_plugin_statusbar_items(s: &DesktopState, p: &Palette) -> Option<El> {
    let items: Vec<_> = s
        .plugins
        .views
        .shared
        .values()
        .filter(|v| v.slot == UiSlot::StatusbarItem)
        .collect();
    if items.is_empty() {
        return None;
    }
    let mut wrap = row()
        .key("plugin-statusbar-slots")
        .gap(4.)
        .center_y()
        .shrink();
    for snap in items {
        wrap = wrap.child(render_ui_snapshot(s, snap, p));
    }
    Some(wrap)
}

/// 槽位 4：Agent 对话内插件工具结果卡片（无视图时返回 `None`）。
pub(super) fn build_plugin_tool_cards(s: &DesktopState, p: &Palette) -> Option<El> {
    let cards: Vec<_> = s
        .plugins
        .views
        .shared
        .values()
        .filter(|v| v.slot == UiSlot::AgentToolCard)
        .collect();
    if cards.is_empty() {
        return None;
    }
    let mut wrap = col().key("plugin-tool-card-slots").w_full().gap(6.);
    for snap in cards {
        wrap = wrap.child(render_ui_snapshot(s, snap, p));
    }
    Some(wrap)
}

/// 槽位 5：客户端私有模态表单与 Toast 浮层（无视图时返回 `None`）。
pub(super) fn build_plugin_modal_and_toast(s: &DesktopState, p: &Palette) -> Option<El> {
    if s.plugins.views.private_modals.is_empty() && s.plugins.views.private_toasts.is_empty() {
        return None;
    }
    let mut layer = col()
        .key("plugin-private-overlay")
        .w_full()
        .px(12.)
        .py(12.)
        .gap(8.);
    for modal in s.plugins.views.private_modals.values() {
        let identity = modal.identity.clone();
        let pid = modal.identity.plugin_id.clone();
        let vid = modal.identity.view_id.clone();
        layer = layer.child(
            col()
                .key(format!("plugin-modal-{pid}-{vid}"))
                .w(420.)
                .px(14.)
                .py(14.)
                .gap(8.)
                .radius(10.)
                .fill(p.overlay)
                .border(1., p.border_strong)
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .child(
                            text(modal.title.clone())
                                .font(ui_text(13., 600., 18.))
                                .color(p.fg_primary)
                                .grow(1.)
                                .min_w(0.),
                        )
                        .child(
                            row()
                                .px(6.)
                                .py(2.)
                                .radius(5.)
                                .hover_fill(p.hover)
                                .on_press(move |st: &mut DesktopState| {
                                    st.send_plugin_ui_action(
                                        identity.clone(),
                                        "close_modal".into(),
                                        BTreeMap::new(),
                                        vec![],
                                    );
                                })
                                .child(text("×").font(ui_text(13., 500., 16.)).color(p.fg_muted)),
                        ),
                )
                .child(render_ui_snapshot(s, modal, p)),
        );
    }
    for toast in &s.plugins.views.private_toasts {
        layer = layer.child(
            row()
                .key(format!(
                    "plugin-toast-{}-{}",
                    toast.identity.plugin_id, toast.identity.view_id
                ))
                .px(10.)
                .py(6.)
                .radius(8.)
                .fill(p.overlay)
                .border(1., p.border_subtle)
                .child(render_ui_snapshot(s, toast, p)),
        );
    }
    Some(layer)
}
