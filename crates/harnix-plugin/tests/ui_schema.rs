use std::collections::BTreeMap;

use harnix_plugin::ui::{
    DiffLineKind, MAX_MODAL_FORM_FIELDS, MAX_SIDEBAR_ITEMS, MAX_STATUSBAR_CHARS,
    MAX_UI_FRAME_BYTES, MAX_UI_VISIBLE_NODES, SemanticTone, StackDirection, UiAction,
    UiButtonAction, UiDiffLine, UiNode, UiPatchError, UiPatchOp, UiPrimitive, UiSelectOption,
    UiSlot, UiTableColumn, UiTableRow, UiTreeItem, UiValidationError, UiViewIdentity, UiViewPatch,
    UiViewSnapshot, apply_patch, parse_action_json, parse_snapshot_json, validate_snapshot,
};

fn base_id(slot: UiSlot, rev: u64) -> UiViewIdentity {
    UiViewIdentity {
        workspace_id: "/ws/demo".into(),
        plugin_id: "acme.ui".into(),
        instance_id: "inst-1".into(),
        generation: 1,
        view_id: "main".into(),
        revision: rev,
        client_id: slot.is_private().then_some(7),
    }
}

fn text_node(key: &str, value: &str) -> UiNode {
    UiNode {
        key: key.into(),
        visible: true,
        primitive: UiPrimitive::Text {
            value: value.into(),
            tone: SemanticTone::Primary,
            bold: false,
        },
    }
}

#[test]
fn all_14_primitives_roundtrip_and_validate() {
    let snapshot = UiViewSnapshot {
        identity: base_id(UiSlot::DrawerTab, 1),
        slot: UiSlot::DrawerTab,
        title: "全原语演示".into(),
        degraded: None,
        root: UiNode {
            key: "root".into(),
            visible: true,
            primitive: UiPrimitive::Scroll {
                max_height: Some(600),
                children: vec![UiNode {
                    key: "stack".into(),
                    visible: true,
                    primitive: UiPrimitive::Stack {
                        direction: StackDirection::Vertical,
                        gap: 8,
                        children: vec![
                            UiNode {
                                key: "card".into(),
                                visible: true,
                                primitive: UiPrimitive::Card {
                                    title: Some("摘要".into()),
                                    tone: SemanticTone::Accent,
                                    children: vec![
                                        text_node("txt", "状态正常"),
                                        UiNode {
                                            key: "badge".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Badge {
                                                label: "OK".into(),
                                                tone: SemanticTone::Success,
                                            },
                                        },
                                    ],
                                },
                            },
                            UiNode {
                                key: "sec".into(),
                                visible: true,
                                primitive: UiPrimitive::Section {
                                    title: "详情".into(),
                                    collapsible: true,
                                    collapsed: false,
                                    children: vec![
                                        UiNode {
                                            key: "md".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Markdown {
                                                source: "**加粗** 与 `行内代码`".into(),
                                            },
                                        },
                                        UiNode {
                                            key: "diff".into(),
                                            visible: true,
                                            primitive: UiPrimitive::CodeDiff {
                                                title: Some("src/lib.rs".into()),
                                                lines: vec![
                                                    UiDiffLine {
                                                        kind: DiffLineKind::Context,
                                                        old_line: Some(1),
                                                        new_line: Some(1),
                                                        text: "fn a() {}".into(),
                                                    },
                                                    UiDiffLine {
                                                        kind: DiffLineKind::Added,
                                                        old_line: None,
                                                        new_line: Some(2),
                                                        text: "fn b() {}".into(),
                                                    },
                                                    UiDiffLine {
                                                        kind: DiffLineKind::Removed,
                                                        old_line: Some(2),
                                                        new_line: None,
                                                        text: "fn old() {}".into(),
                                                    },
                                                ],
                                            },
                                        },
                                        UiNode {
                                            key: "tree".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Tree {
                                                items: vec![UiTreeItem {
                                                    id: "n1".into(),
                                                    label: "src".into(),
                                                    badge: Some("2".into()),
                                                    tone: SemanticTone::Muted,
                                                    expanded: true,
                                                    children: vec![],
                                                }],
                                                selected_id: Some("n1".into()),
                                            },
                                        },
                                        UiNode {
                                            key: "table".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Table {
                                                columns: vec![UiTableColumn {
                                                    id: "name".into(),
                                                    title: "名称".into(),
                                                }],
                                                rows: vec![UiTableRow {
                                                    id: "r1".into(),
                                                    cells: vec!["示例".into()],
                                                    tone: SemanticTone::Mono,
                                                }],
                                                selected_id: Some("r1".into()),
                                            },
                                        },
                                        UiNode {
                                            key: "btn".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Button {
                                                label: "打开".into(),
                                                action_id: "open".into(),
                                                tone: SemanticTone::Accent,
                                                disabled: false,
                                                semantics: UiButtonAction::OpenFile {
                                                    path: "src/lib.rs".into(),
                                                    line: Some(10),
                                                },
                                            },
                                        },
                                        UiNode {
                                            key: "input".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Input {
                                                name: "query".into(),
                                                value: "".into(),
                                                placeholder: "搜索...".into(),
                                                search_debounce: true,
                                                disabled: false,
                                            },
                                        },
                                        UiNode {
                                            key: "toggle".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Toggle {
                                                name: "strict".into(),
                                                label: "严格模式".into(),
                                                checked: true,
                                                disabled: false,
                                            },
                                        },
                                        UiNode {
                                            key: "select".into(),
                                            visible: true,
                                            primitive: UiPrimitive::Select {
                                                name: "mode".into(),
                                                label: "模式".into(),
                                                value: "fast".into(),
                                                options: vec![
                                                    UiSelectOption {
                                                        value: "fast".into(),
                                                        label: "快速".into(),
                                                    },
                                                    UiSelectOption {
                                                        value: "full".into(),
                                                        label: "完整".into(),
                                                    },
                                                ],
                                                disabled: false,
                                            },
                                        },
                                    ],
                                },
                            },
                        ],
                    },
                }],
            },
        },
    };

    let raw = serde_json::to_string(&snapshot).unwrap();
    let parsed = parse_snapshot_json(&raw).unwrap();
    assert_eq!(parsed, snapshot);
}

#[test]
fn enforces_limits_and_slot_constraints() {
    // 1000 可见节点刚好通过，1001 拒绝
    let children_ok: Vec<_> = (0..MAX_UI_VISIBLE_NODES - 1)
        .map(|i| text_node(&format!("n-{i}"), "x"))
        .collect();
    let snap_ok = UiViewSnapshot {
        identity: base_id(UiSlot::DrawerTab, 1),
        slot: UiSlot::DrawerTab,
        title: "上限".into(),
        degraded: None,
        root: UiNode {
            key: "root".into(),
            visible: true,
            primitive: UiPrimitive::Stack {
                direction: StackDirection::Vertical,
                gap: 0,
                children: children_ok,
            },
        },
    };
    validate_snapshot(&snap_ok).unwrap();

    let mut children_over = match snap_ok.root.primitive {
        UiPrimitive::Stack { ref children, .. } => children.clone(),
        _ => unreachable!(),
    };
    children_over.push(text_node("overflow", "x"));
    let snap_over = UiViewSnapshot {
        root: UiNode {
            key: "root".into(),
            visible: true,
            primitive: UiPrimitive::Stack {
                direction: StackDirection::Vertical,
                gap: 0,
                children: children_over,
            },
        },
        ..snap_ok.clone()
    };
    assert!(matches!(
        validate_snapshot(&snap_over),
        Err(UiValidationError::TooManyVisibleNodes { .. })
    ));

    // 256 KiB 字节上限
    let huge = UiViewSnapshot {
        root: text_node("huge", &"a".repeat(MAX_UI_FRAME_BYTES + 1)),
        ..snap_ok.clone()
    };
    assert!(matches!(
        validate_snapshot(&huge),
        Err(UiValidationError::FrameTooLarge { .. })
    ));

    // Sidebar 超过 15 条拒绝
    let sb = UiViewSnapshot {
        identity: base_id(UiSlot::SidebarSection, 1),
        slot: UiSlot::SidebarSection,
        root: UiNode {
            key: "root".into(),
            visible: true,
            primitive: UiPrimitive::Stack {
                direction: StackDirection::Vertical,
                gap: 2,
                children: (0..MAX_SIDEBAR_ITEMS + 1)
                    .map(|i| text_node(&format!("s-{i}"), "item"))
                    .collect(),
            },
        },
        ..snap_ok.clone()
    };
    assert!(matches!(
        validate_snapshot(&sb),
        Err(UiValidationError::TooManySidebarItems { .. })
    ));

    // Statusbar 超过 16 字或包含复杂原语拒绝
    let st_long = UiViewSnapshot {
        identity: base_id(UiSlot::StatusbarItem, 1),
        slot: UiSlot::StatusbarItem,
        root: text_node("st", &"字".repeat(MAX_STATUSBAR_CHARS + 1)),
        ..snap_ok.clone()
    };
    assert!(matches!(
        validate_snapshot(&st_long),
        Err(UiValidationError::TooManyStatusbarChars { .. })
    ));

    // ModalForm 超过 6 项或缺少 client_id 拒绝
    let mut modal_id = base_id(UiSlot::ModalForm, 1);
    modal_id.client_id = None;
    let modal_no_client = UiViewSnapshot {
        identity: modal_id,
        slot: UiSlot::ModalForm,
        root: text_node("m", "hi"),
        ..snap_ok.clone()
    };
    assert!(matches!(
        validate_snapshot(&modal_no_client),
        Err(UiValidationError::PrivateSlotMissingClientId(
            UiSlot::ModalForm
        ))
    ));

    let modal_too_many = UiViewSnapshot {
        identity: base_id(UiSlot::ModalForm, 1),
        slot: UiSlot::ModalForm,
        root: UiNode {
            key: "root".into(),
            visible: true,
            primitive: UiPrimitive::Stack {
                direction: StackDirection::Vertical,
                gap: 4,
                children: (0..MAX_MODAL_FORM_FIELDS + 1)
                    .map(|i| UiNode {
                        key: format!("f-{i}"),
                        visible: true,
                        primitive: UiPrimitive::Input {
                            name: format!("f{i}"),
                            value: String::new(),
                            placeholder: String::new(),
                            search_debounce: false,
                            disabled: false,
                        },
                    })
                    .collect(),
            },
        },
        ..snap_ok
    };
    assert!(matches!(
        validate_snapshot(&modal_too_many),
        Err(UiValidationError::TooManyModalFormFields { .. })
    ));
}

#[test]
fn rejects_unsafe_markdown_and_privileged_commands() {
    for bad_md in [
        "<script>alert(1)</script>",
        "![tracker](https://evil.example/a.png)",
        "<img src=\"http://evil.example/x.png\">",
        "<a onclick=\"boom()\">x</a>",
        "[click](javascript:alert(1))",
    ] {
        let snap = UiViewSnapshot {
            identity: base_id(UiSlot::DrawerTab, 1),
            slot: UiSlot::DrawerTab,
            title: "安全".into(),
            degraded: None,
            root: UiNode {
                key: "md".into(),
                visible: true,
                primitive: UiPrimitive::Markdown {
                    source: bad_md.into(),
                },
            },
        };
        assert!(
            matches!(
                validate_snapshot(&snap),
                Err(UiValidationError::UnsafeMarkdown(_))
            ),
            "should reject markdown: {bad_md}"
        );
    }

    for bad_cmd in ["plugin.install foo", "plugin.grant fs", "host.exec sh"] {
        let snap = UiViewSnapshot {
            identity: base_id(UiSlot::DrawerTab, 1),
            slot: UiSlot::DrawerTab,
            title: "按钮".into(),
            degraded: None,
            root: UiNode {
                key: "btn".into(),
                visible: true,
                primitive: UiPrimitive::Button {
                    label: "危险".into(),
                    action_id: "bad".into(),
                    tone: SemanticTone::Danger,
                    disabled: false,
                    semantics: UiButtonAction::RunCommand {
                        command: bad_cmd.into(),
                    },
                },
            },
        };
        assert!(
            matches!(
                validate_snapshot(&snap),
                Err(UiValidationError::ForbiddenAction(_))
            ),
            "should reject command: {bad_cmd}"
        );
    }

    let bad_open = UiViewSnapshot {
        identity: base_id(UiSlot::DrawerTab, 1),
        slot: UiSlot::DrawerTab,
        title: "越界".into(),
        degraded: None,
        root: UiNode {
            key: "btn".into(),
            visible: true,
            primitive: UiPrimitive::Button {
                label: "打开".into(),
                action_id: "open".into(),
                tone: SemanticTone::Accent,
                disabled: false,
                semantics: UiButtonAction::OpenFile {
                    path: "../secret".into(),
                    line: None,
                },
            },
        },
    };
    assert!(matches!(
        validate_snapshot(&bad_open),
        Err(UiValidationError::ForbiddenAction(_))
    ));
}

#[test]
fn apply_patch_handles_ok_gap_out_of_order_and_stale() {
    let snap = UiViewSnapshot {
        identity: base_id(UiSlot::DrawerTab, 1),
        slot: UiSlot::DrawerTab,
        title: "补丁".into(),
        degraded: None,
        root: UiNode {
            key: "root".into(),
            visible: true,
            primitive: UiPrimitive::Stack {
                direction: StackDirection::Vertical,
                gap: 4,
                children: vec![text_node("cnt", "0")],
            },
        },
    };

    let patch_ok = UiViewPatch {
        identity: base_id(UiSlot::DrawerTab, 2),
        base_revision: 1,
        ops: vec![
            UiPatchOp::UpdateText {
                key: "cnt".into(),
                value: "1".into(),
            },
            UiPatchOp::InsertChild {
                parent_key: "root".into(),
                index: 1,
                node: text_node("extra", "added"),
            },
        ],
    };
    let next = apply_patch(&snap, &patch_ok).unwrap();
    assert_eq!(next.identity.revision, 2);

    // 乱序
    assert!(matches!(
        apply_patch(&next, &patch_ok),
        Err(UiPatchError::OutOfOrder { current: 2, got: 1 })
    ));

    // 版本缺口
    let gap = UiViewPatch {
        identity: base_id(UiSlot::DrawerTab, 5),
        base_revision: 4,
        ops: vec![],
    };
    assert!(matches!(
        apply_patch(&next, &gap),
        Err(UiPatchError::RevisionGap {
            expected: 2,
            got: 4
        })
    ));

    // 陈旧实例
    let mut stale_id = base_id(UiSlot::DrawerTab, 3);
    stale_id.generation = 99;
    let stale = UiViewPatch {
        identity: stale_id,
        base_revision: 2,
        ops: vec![],
    };
    assert!(matches!(
        apply_patch(&next, &stale),
        Err(UiPatchError::StaleIdentity)
    ));

    // duplicate key JSON rejected on action
    let action = UiAction {
        request_id: "r1".into(),
        identity: base_id(UiSlot::DrawerTab, 2),
        action_id: "inc".into(),
        form_values: BTreeMap::new(),
        selected_ids: vec![],
        readonly_query: false,
    };
    let raw_action = serde_json::to_string(&action).unwrap();
    assert_eq!(parse_action_json(&raw_action).unwrap(), action);
    assert!(matches!(
        parse_action_json(r#"{"request_id":"a","request_id":"b"}"#),
        Err(UiValidationError::InvalidJson(_))
    ));
}
