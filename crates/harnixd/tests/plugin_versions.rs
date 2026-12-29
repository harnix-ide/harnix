#[path = "support/versioned.rs"]
mod fixture;
use fixture::*;
use harnixd::plugins::PluginHost;
use std::fs;
#[test]
fn unopened_workspace_keeps_v1() {
    let home = tempfile::tempdir().unwrap();
    let a = ctx(&home.path().join("A"));
    let b = ctx(&home.path().join("B"));
    let h = PluginHost::open(home.path()).unwrap();
    h.store().install(stage(&h, &a, "1.0.0")).unwrap();
    for c in [&a, &b] {
        h.scopes()
            .enable_installed(&c.workspace_root, "acme.review", None, 0, &|_| 0)
            .unwrap();
    }
    let old = h.store().read_lock().unwrap();
    fs::write(
        h.store().lock_path(),
        harnix_plugin::encode_lock(&old).unwrap(),
    )
    .unwrap();
    drop(h);
    let h = PluginHost::open(home.path()).unwrap();
    let id = register(&h, &a, "1.1.0");
    assert_eq!(register(&h, &a, "1.1.0"), id);
    assert_eq!(h.store().read_ledger().unwrap().records.len(), 2);
    assert!(home.path().join("plugins.lock.json.v1").is_file());
    assert!(h.store().install(stage(&h, &a, "2.0.0")).is_err());
    h.store().prune_unreferenced_objects().unwrap();
    drop(h);
    let h = PluginHost::open(home.path()).unwrap();
    assert_eq!(
        h.store().recover(&b.workspace_root).unwrap()[0]
            .package
            .manifest
            .version,
        "1.0.0"
    );
    assert_eq!(h.store().object_copy_count(), 2);
    assert!(
        h.snapshot(&b.workspace_root)
            .packages
            .iter()
            .any(|p| p.enabled && p.version == "1.0.0")
    );
}
#[test]
fn corrupt_lock_stays_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let c = ctx(&root.join("work"));
    fs::write(root.join("plugins.lock.json"), b"{oops").unwrap();
    let h = PluginHost::open(root).unwrap();
    assert!(h.store().read_ledger().is_err());
    assert!(h.store().install(stage(&h, &c, "1.0.0")).is_err());
    assert_eq!(fs::read(h.store().lock_path()).unwrap(), b"{oops");
}

#[test]
fn prune_and_uninstall_ignore_workspace_stray_file() {
    let home = tempfile::tempdir().unwrap();
    let a = ctx(&home.path().join("A"));
    let h = PluginHost::open(home.path()).unwrap();
    let one = register(&h, &a, "1.0.0");
    let ws_dir = home.path().join("plugins/workspaces");
    fs::create_dir_all(&ws_dir).unwrap();
    fs::write(ws_dir.join(".DS_Store"), b"stray").unwrap();
    h.store().prune_unreferenced_objects().unwrap();
    h.store().uninstall_record(&one).unwrap();
    assert!(h.store().read_ledger().unwrap().records.is_empty());
}
