#[path = "support/versioned.rs"]
mod fixture;
use fixture::*;
use harnixd::plugins::{PluginHost, RequestContext, switch::SwitchPlan};

fn select(h: &PluginHost, ctx: &mut RequestContext, id: &str) {
    ctx.catalog_revision = h.snapshot(&ctx.workspace_root).revision;
    let p = SwitchPlan::select(h, ctx, id).unwrap();
    ctx.catalog_revision = h.switch_batch(ctx, p).unwrap();
}
fn instance(h: &PluginHost, c: &RequestContext) -> String {
    h.snapshot(&c.workspace_root).instances["acme.review"]
        .reference
        .instance_id
        .clone()
}
fn version(h: &PluginHost, c: &RequestContext) -> String {
    h.snapshot(&c.workspace_root).instances["acme.review"]
        .package
        .version
        .clone()
}
#[test]
fn upgrade_a_keep_b() {
    let home = tempfile::tempdir().unwrap();
    let (mut a, mut b) = (ctx(&home.path().join("A")), ctx(&home.path().join("B")));
    let h = PluginHost::open(home.path()).unwrap();
    let one = register(&h, &a, "1.0.0");
    select(&h, &mut a, &one);
    select(&h, &mut b, &one);
    let before = instance(&h, &b);
    let two = register(&h, &a, "1.1.0");
    select(&h, &mut a, &two);
    assert_eq!(instance(&h, &b), before);
    assert!(h.store().uninstall_record(&one).is_err());
    drop(h);
    let h = PluginHost::open(home.path()).unwrap();
    assert_eq!(version(&h, &a), "1.1.0");
    assert_eq!(version(&h, &b), "1.0.0");
}
#[test]
fn rollback_fresh_instance() {
    let home = tempfile::tempdir().unwrap();
    let mut a = ctx(&home.path().join("A"));
    let h = PluginHost::open(home.path()).unwrap();
    let one = register(&h, &a, "1.0.0");
    select(&h, &mut a, &one);
    let original = instance(&h, &a);
    let token = h
        .scopes()
        .cancel_token(&a.workspace_root, &original)
        .unwrap();
    let two = register(&h, &a, "1.1.0");
    select(&h, &mut a, &two);
    assert!(token.load(std::sync::atomic::Ordering::Acquire));
    let plan = SwitchPlan::rollback(&h, &a).unwrap();
    h.switch_batch(&a, plan).unwrap();
    assert_eq!(version(&h, &a), "1.0.0");
    assert_ne!(instance(&h, &a), original);
}
#[test]
fn dependency_group_is_atomic() {
    let home = tempfile::tempdir().unwrap();
    let mut a = ctx(&home.path().join("A"));
    let h = PluginHost::open(home.path()).unwrap();
    let one = register(&h, &a, "1.0.0");
    select(&h, &mut a, &one);
    let two = register(&h, &a, "1.1.0");
    let mut plan = SwitchPlan::select(&h, &a, &two).unwrap();
    plan.next
        .selected
        .insert("acme.missing".into(), "missing".into());
    assert!(h.switch_batch(&a, plan).is_err());
    assert_eq!(version(&h, &a), "1.0.0");
}
#[test]
fn busy_writer_holds_switch() {
    let home = tempfile::tempdir().unwrap();
    let a = ctx(&home.path().join("A"));
    let h = PluginHost::open(home.path()).unwrap();
    let one = register(&h, &a, "1.0.0");
    let plan = SwitchPlan::select(&h, &a, &one).unwrap();
    let _lease = h
        .scopes()
        .begin_use(&a.workspace_root, "acme.review")
        .unwrap();
    assert_eq!(h.switch_batch(&a, plan).unwrap_err().code, "SWITCH_BUSY");
    assert!(h.snapshot(&a.workspace_root).instances.is_empty());
}
#[test]
fn uninstall_names_dependency_user() {
    use harnixd::plugins::import::Importer;
    use std::fs;
    let home = tempfile::tempdir().unwrap();
    let a = ctx(&home.path().join("A"));
    let h = PluginHost::open(home.path()).unwrap();
    let one = register(&h, &a, "1.0.0");
    let dir = home.path().join("consumer");
    package(&dir, "1.0.0");
    let file = dir.join("harnix-plugin.json");
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    json["id"] = "acme.consumer".into();
    json["dependencies"] = serde_json::json!([{"id":"acme.review","version":"^1"}]);
    fs::write(file, json.to_string()).unwrap();
    let i = Importer::new(h.store().staging_dir());
    let p = i.preview(&a, &dir).unwrap();
    let staged = i.confirm(&a, &p.ticket).unwrap();
    let mut r = staged.install_record().unwrap();
    r.dependencies.insert("acme.review".into(), one.clone());
    let target = h.store().register(staged, r, 1).unwrap();
    let err = h.store().uninstall_record(&one).unwrap_err();
    assert!(err.message.contains("acme.consumer"));
    let mut plan = SwitchPlan::select(&h, &a, &target).unwrap();
    assert_eq!(plan.next.selected.len(), 2);
    plan.next.selected.remove("acme.review");
    assert!(h.switch_batch(&a, plan).is_err());
    assert!(h.snapshot(&a.workspace_root).enabled_ids().is_empty());
}

#[test]
fn rollback_target_only_reverts_named_plugin() {
    use harnixd::plugins::import::Importer;
    use std::fs;
    let home = tempfile::tempdir().unwrap();
    let mut a = ctx(&home.path().join("A"));
    let h = PluginHost::open(home.path()).unwrap();
    let v1 = register(&h, &a, "1.0.0");
    select(&h, &mut a, &v1);
    let orig_review = instance(&h, &a);
    let v2 = register(&h, &a, "1.1.0");
    select(&h, &mut a, &v2);

    let dir = home.path().join("appearance");
    package(&dir, "1.0.0");
    let file = dir.join("harnix-plugin.json");
    let mut m: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    m["id"] = "acme.appearance".into();
    fs::write(file, m.to_string()).unwrap();
    let i = Importer::new(h.store().staging_dir());
    let p = i.preview(&a, &dir).unwrap();
    let staged = i.confirm(&a, &p.ticket).unwrap();
    let rec = staged.install_record().unwrap();
    let rev = h.store().read_ledger().unwrap().revision;
    let app_key = h.store().register(staged, rec, rev).unwrap();
    select(&h, &mut a, &app_key);

    let app_before = h.snapshot(&a.workspace_root).instances["acme.appearance"]
        .reference
        .instance_id
        .clone();
    assert_eq!(
        SwitchPlan::rollback_target(&h, &a, "foo.missing")
            .unwrap_err()
            .code,
        "NO_ROLLBACK"
    );
    let plan = SwitchPlan::rollback_target(&h, &a, "acme.review").unwrap();
    h.switch_batch(&a, plan).unwrap();
    assert_eq!(version(&h, &a), "1.0.0");
    assert_ne!(instance(&h, &a), orig_review);
    let app_after = h.snapshot(&a.workspace_root).instances["acme.appearance"]
        .reference
        .instance_id
        .clone();
    assert_eq!(app_after, app_before);
}

#[test]
fn rollback_target_returns_no_rollback_when_prev_uninstalled() {
    use harnixd::plugins::import::Importer;
    use std::fs;
    let home = tempfile::tempdir().unwrap();
    let mut a = ctx(&home.path().join("A"));
    let h = PluginHost::open(home.path()).unwrap();
    let r1 = register(&h, &a, "1.0.0");
    select(&h, &mut a, &r1);
    let r2 = register(&h, &a, "1.1.0");
    select(&h, &mut a, &r2);

    // 启用另一个插件使 r1 脱离 previous，仅留在软历史 previous_versions 中
    let dir = home.path().join("appearance");
    package(&dir, "1.0.0");
    let file = dir.join("harnix-plugin.json");
    let mut m: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    m["id"] = "acme.appearance".into();
    fs::write(&file, m.to_string()).unwrap();
    let i = Importer::new(h.store().staging_dir());
    let p = i.preview(&a, &dir).unwrap();
    let staged = i.confirm(&a, &p.ticket).unwrap();
    let rec = staged.install_record().unwrap();
    let rev = h.store().read_ledger().unwrap().revision;
    let app_key = h.store().register(staged, rec, rev).unwrap();
    select(&h, &mut a, &app_key);

    // 软历史不阻塞卸载；卸载后回退目标应统一报 NO_ROLLBACK
    h.store().uninstall_record(&r1).unwrap();
    let err = SwitchPlan::rollback_target(&h, &a, "acme.review").unwrap_err();
    assert_eq!(err.code, "NO_ROLLBACK");
}
