use harnix_plugin::{
    Action, AgentLimits, CallContext, CapabilityDecl, CapabilityGrant, Contribution,
    ContributionKind, Decision, Event, ExecutionSide, GrantEffect, Instance, InstanceRef,
    MockPluginHost, PackageRef, State, build_catalog, decide, transition,
};

fn pkg_ref(id: &str, source: &str, digest: &str) -> PackageRef {
    PackageRef {
        id: id.into(),
        source: source.into(),
        version: "1.0.0".into(),
        content_sha256: digest.into(),
    }
}

fn instance_ref(ws: &str, plugin_id: &str, instance_id: &str, generation: u64) -> InstanceRef {
    InstanceRef {
        workspace: ws.into(),
        plugin_id: plugin_id.into(),
        instance_id: instance_id.into(),
        generation,
    }
}

fn base_context() -> CallContext {
    let digest = "1".repeat(64);
    let active = instance_ref("/ws/a", "acme.reader", "inst-1", 1);
    let grant = CapabilityGrant {
        user_id: "alice".into(),
        workspace: "/ws/a".into(),
        source: "third-party:acme.reader".into(),
        plugin_id: "acme.reader".into(),
        content_sha256: digest.clone(),
        resource: "fs".into(),
        action: "read".into(),
        scope: vec!["src/**".into()],
        effect: GrantEffect::Allow,
        revoked: false,
    };
    CallContext {
        user_id: "alice".into(),
        workspace: "/ws/a".into(),
        package: pkg_ref("acme.reader", "third-party:acme.reader", &digest),
        target_instance: active.clone(),
        active_instance: Some(active),
        has_workspace_access: true,
        has_write_control: false,
        manifest_capabilities: vec![CapabilityDecl {
            resource: "fs".into(),
            action: "read".into(),
            scope: vec!["src/**".into()],
            args_allow: vec![],
        }],
        grants: vec![grant],
        host_policy_denies: vec![],
        caller_allows: true,
        agent_limits: AgentLimits::default(),
        interactive: false,
    }
}

#[test]
fn grants_stay_scoped() {
    let read = Action {
        resource: "fs".into(),
        action: "read".into(),
        target: "src/lib.rs".into(),
        requires_write_control: false,
        is_text_declaration_only: false,
    };

    let allowed = base_context();

    // 1. 未获准的工作区
    let mut wrong_ws = base_context();
    wrong_ws.workspace = "/ws/b".into();
    wrong_ws.target_instance.workspace = "/ws/b".into();
    wrong_ws.active_instance.as_mut().unwrap().workspace = "/ws/b".into();

    // 2. 来源变化
    let mut wrong_source = base_context();
    wrong_source.package.source = "third-party:other".into();

    // 3. 内容摘要变化
    let mut wrong_digest = base_context();
    wrong_digest.package.content_sha256 = "2".repeat(64);

    // 4. 过期实例
    let mut stale_inst = base_context();
    stale_inst.active_instance = Some(instance_ref("/ws/a", "acme.reader", "inst-2", 2));

    // 5. 越界动作（授权缩小为 docs/**，目标仍是 src/lib.rs）
    let mut out_of_scope = base_context();
    out_of_scope.grants[0].scope = vec!["docs/**".into()];

    // 6. 已撤销
    let mut revoked = base_context();
    revoked.grants[0].revoked = true;

    // 7. 明确拒绝优先于允许
    let mut explicit_deny = base_context();
    explicit_deny.grants.push(CapabilityGrant {
        effect: GrantEffect::Deny,
        ..explicit_deny.grants[0].clone()
    });

    // 8. Agent 限制禁止
    let mut agent_denied = base_context();
    agent_denied
        .agent_limits
        .denied_capabilities
        .push("fs.read".into());

    // 9. 无头模式下需要询问转拒绝（未授出 grant，但清单声明了该能力，interactive = false）
    let mut headless_ask = base_context();
    headless_ask.grants.clear();
    headless_ask.interactive = false;

    // 10. 空能力列表纯文本插件不能推导出执行权
    let mut empty_caps = base_context();
    empty_caps.manifest_capabilities.clear();
    empty_caps.grants.clear();
    empty_caps.interactive = true;

    let denied = vec![
        wrong_ws,
        wrong_source,
        wrong_digest,
        stale_inst,
        out_of_scope,
        revoked,
        explicit_deny,
        agent_denied,
        headless_ask,
        empty_caps,
    ];

    let mut host = MockPluginHost::default();
    assert_eq!(host.call(&allowed, &read), Decision::Allow);
    for ctx in denied {
        assert_eq!(host.call(&ctx, &read), Decision::Deny);
    }
    assert_eq!(host.calls.len(), 1);
    assert_eq!(host.denied_reasons.len(), 10);

    // 交互模式下清单已声明但尚未授出 -> Ask
    let mut interactive = base_context();
    interactive.grants.clear();
    interactive.interactive = true;
    assert_eq!(decide(&interactive, &read), Decision::Ask);
}

#[test]
fn late_unload() {
    let base = Instance {
        reference: instance_ref("/ws/a", "acme.review", "inst-1", 1),
        package: pkg_ref("acme.review", "local:review", &"a".repeat(64)),
        state: State::Installed,
        declarative_only: true,
    };
    let old = transition(&base, Event::Enable(base.reference.clone())).unwrap();
    assert_eq!(old.state, State::Loaded);

    // 停用后再立即启用同一版本，得到新实例身份与更高代次
    let disabled = transition(&old, Event::Disable(old.reference.clone())).unwrap();
    assert_eq!(disabled.state, State::Installed);

    let new_ref = instance_ref("/ws/a", "acme.review", "inst-2", 2);
    let new = transition(&disabled, Event::Enable(new_ref)).unwrap();
    assert_eq!(new.state, State::Loaded);
    assert_ne!(old.reference, new.reference);

    // 迟到的旧实例注销事件必须被拒绝，不能动摇新实例状态
    assert!(transition(&new, Event::Disable(old.reference.clone())).is_err());
    assert_eq!(new.state, State::Loaded);

    // 纯声明包不能进入 Active（无外部运行时）
    assert!(transition(&new, Event::Activate(new.reference.clone())).is_err());
}

#[test]
fn catalog_order() {
    let inst_a = instance_ref("/ws/a", "acme.alpha", "inst-a", 1);
    let inst_b = instance_ref("/ws/a", "acme.beta", "inst-b", 1);

    let items = vec![
        Contribution {
            plugin_id: "acme.alpha".into(),
            kind: ContributionKind::Command,
            local_name: "check".into(),
            title: "Alpha Check".into(),
            source_label: "local:alpha".into(),
            side: ExecutionSide::Server,
            instance: inst_a.clone(),
        },
        Contribution {
            plugin_id: "acme.beta".into(),
            kind: ContributionKind::Command,
            local_name: "check".into(),
            title: "Beta Check".into(),
            source_label: "local:beta".into(),
            side: ExecutionSide::Server,
            instance: inst_b.clone(),
        },
        Contribution {
            plugin_id: "acme.alpha".into(),
            kind: ContributionKind::Skill,
            local_name: "impact".into(),
            title: "Impact Skill".into(),
            source_label: "local:alpha".into(),
            side: ExecutionSide::Server,
            instance: inst_a.clone(),
        },
    ];
    let mut reversed = items.clone();
    reversed.reverse();

    let snap_a = build_catalog(&items).unwrap();
    let snap_b = build_catalog(&reversed).unwrap();
    assert_eq!(snap_a, snap_b);

    // 短名 `check` 在两个插件间有歧义 -> 只保留全名，不暴露短名；无歧义短名 `impact` 可查
    assert!(
        snap_a
            .resolve_short(ContributionKind::Command, "check")
            .is_none()
    );
    assert!(
        snap_a
            .resolve_full(ContributionKind::Command, "acme.alpha:check")
            .is_some()
    );
    assert!(
        snap_a
            .resolve_full(ContributionKind::Command, "acme.beta:check")
            .is_some()
    );
    assert_eq!(
        snap_a
            .resolve_short(ContributionKind::Skill, "impact")
            .unwrap()
            .full_name,
        "acme.alpha:impact"
    );

    // 同插件全名冲突拒绝
    let duplicate = vec![items[0].clone(), items[0].clone()];
    assert!(build_catalog(&duplicate).is_err());

    // 禁止插件注册客户端处理器
    let mut bad_side = items[0].clone();
    bad_side.side = ExecutionSide::Client;
    assert!(build_catalog(&[bad_side]).is_err());
}

#[test]
fn file_targets_are_relative_paths_not_scope_patterns() {
    let mut ctx = base_context();
    ctx.manifest_capabilities[0].scope = vec!["workspace/src/**".into()];
    let read = |target: &str| {
        decide(
            &ctx,
            &Action {
                resource: "fs".into(),
                action: "read".into(),
                target: target.into(),
                requires_write_control: false,
                is_text_declaration_only: false,
            },
        )
    };
    assert_eq!(read("src/file"), Decision::Allow);
    for name in [
        "workspace/src/file",
        "src/../private",
        "src\\..\\other",
        " src/file",
    ] {
        assert_eq!(read(name), Decision::Deny, "{name}");
    }
}
