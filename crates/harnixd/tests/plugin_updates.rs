#[path = "support/versioned.rs"]
mod fixture;
use fixture::*;
use harnix_plugin::registry::parse_index;
use harnixd::plugins::{
    PluginError, PluginHost,
    switch::SwitchPlan,
    updates::{check_grouped, compare_update},
};

const INDEX: &[u8] = include_bytes!("fixtures/plugins/index.json");

#[test]
fn index_validation() {
    assert_eq!(parse_index(INDEX).unwrap().len(), 1);
    let mut json: serde_json::Value = serde_json::from_slice(INDEX).unwrap();
    let first = json["entries"][0].clone();
    json["entries"].as_array_mut().unwrap().push(first);
    assert!(parse_index(&serde_json::to_vec(&json).unwrap()).is_err());
    for (field, v) in [
        ("url", "file:///tmp/foo"),
        ("commit", "main"),
        ("subdir", "../bad"),
        ("status", "revoke"),
        ("content_sha256", "a"),
    ] {
        let mut data: serde_json::Value = serde_json::from_slice(INDEX).unwrap();
        data["entries"][0][field] = v.into();
        assert!(parse_index(&serde_json::to_vec(&data).unwrap()).is_err())
    }
}
fn record() -> harnix_plugin::InstallRecord {
    let t = tempfile::tempdir().unwrap();
    let h = PluginHost::open(t.path()).unwrap();
    let a = ctx(&t.path().join("a"));
    let mut r = stage(&h, &a, "1.0.0").install_record().unwrap();
    r.source.kind = "git".into();
    r.source.url = Some("https://example.org/review.git".into());
    r.source.commit = Some("a".repeat(40));
    r.source.path = None;
    r.source.git_ref = Some("main".into());
    r
}
#[test]
fn sibling_only_change() {
    let r = record();
    let mut new = r.clone();
    new.source.commit = Some("b".repeat(40));
    assert_eq!(compare_update(&r, &new), "unchanged");
}
#[test]
fn template_changed_same_manifest() {
    let r = record();
    let mut new = r.clone();
    new.package.content_sha256 = "b".repeat(64);
    assert_eq!(compare_update(&r, &new), "review");
    new.owner_id = Some("new".into());
    assert_eq!(compare_update(&r, &new), "source_changed");
}
#[test]
fn one_fetch_per_repo() {
    let r = record();
    let mut b = r.clone();
    b.package.id = "acme.appearance".into();
    b.subdir = Some("plugins/theme".into());
    let mut calls = 0;
    let results = check_grouped(&[r, b], |_| {
        calls += 1;
        Ok(vec![])
    });
    assert_eq!(calls, 1);
    assert_eq!(results.len(), 2);
}
#[test]
fn registry_offline_keeps_lock() {
    let mut r = record();
    r.source.kind = "registry".into();
    let before = r.clone();
    let offers = check_grouped(std::slice::from_ref(&r), |_| {
        Err(PluginError::new("OFFLINE", "离线"))
    });
    assert_eq!(offers[0].status, "failed");
    assert_eq!(r, before);
}
#[test]
fn source_changed_during_check() {
    let t = tempfile::tempdir().unwrap();
    let h = PluginHost::open(t.path()).unwrap();
    let mut a = ctx(&t.path().join("A"));
    let id = register(&h, &a, "1.0.0");
    a.catalog_revision = h
        .switch_batch(&a, SwitchPlan::select(&h, &a, &id).unwrap())
        .unwrap();
    let newer = register(&h, &a, "1.1.0");
    let offers = h.check_updates(&a, &[]).unwrap();
    assert_eq!(offers[0].status, "manual");
    let p = SwitchPlan::select(&h, &a, &newer).unwrap();
    h.switch_batch(&a, p).unwrap();
    assert!(!h.offer_current(&a, &offers[0]).unwrap());
}
#[test]
fn pinned_and_manual_never_fetch() {
    let mut pinned = record();
    pinned.source.git_ref = pinned.source.commit.clone();
    let mut local = pinned.clone();
    local.source.kind = "local_copy".into();
    let statuses = check_grouped(&[pinned, local], |_| panic!("不应访问网络"))
        .into_iter()
        .map(|o| o.status)
        .collect::<Vec<_>>();
    assert_eq!(statuses, ["pinned", "manual"]);
}
#[test]
fn moved_tag_is_reviewed() {
    let mut old = record();
    old.source.git_ref = Some("refs/tags/release".into());
    let mut new = old.clone();
    new.source.commit = Some("c".repeat(40));
    new.package.version = "2.0.0".into();
    new.package.content_sha256 = "b".repeat(64);
    assert_eq!(compare_update(&old, &new), "review");
}

#[test]
fn registry_archive_upgrade_same_origin_allowed_cross_origin_rejected() {
    let mut old = record();
    old.source.kind = "registry".into();
    old.source.url = Some("https://idx.example/index.json".into());
    old.source.git_ref = None;
    old.source.commit = None;
    old.source.path = Some("https://cdn.example/acme-review-1.0.0.hpx".into());

    let mut same_origin = old.clone();
    same_origin.package.version = "1.1.0".into();
    same_origin.package.content_sha256 = "b".repeat(64);
    same_origin.source.path = Some("https://cdn.example/acme-review-1.1.0.hpx".into());
    assert_eq!(compare_update(&old, &same_origin), "available");

    let mut cross_origin = same_origin.clone();
    cross_origin.source.path = Some("https://other.example/acme-review-1.1.0.hpx".into());
    assert_eq!(compare_update(&old, &cross_origin), "source_changed");

    let mut git_old = record();
    git_old.source.kind = "registry".into();
    git_old.source.url = Some("https://idx.example/index.json".into());
    git_old.source.git_ref = None;
    git_old.source.path = Some("https://git.example/acme/review.git".into());
    let mut git_new = git_old.clone();
    git_new.package.version = "1.1.0".into();
    git_new.package.content_sha256 = "c".repeat(64);
    git_new.source.path = Some("https://git.example/acme/review-v2.git".into());
    assert_eq!(compare_update(&git_old, &git_new), "source_changed");

    // 共享域名下的归档升级：允许版本号目录变更，拒绝跨组织、跨仓库或跨目录
    let mut gh_old = old.clone();
    gh_old.source.path =
        Some("https://github.com/acme/review/releases/download/v1.0.0/pkg.hpx".into());
    let mut gh_next = same_origin.clone();
    gh_next.source.path =
        Some("https://github.com/acme/review/releases/download/v1.1.0/pkg.hpx".into());
    assert_eq!(compare_update(&gh_old, &gh_next), "available");

    let mut gh_other_org = gh_next.clone();
    gh_other_org.source.path =
        Some("https://github.com/evil/review/releases/download/v1.1.0/pkg.hpx".into());
    assert_eq!(compare_update(&gh_old, &gh_other_org), "source_changed");

    let mut gh_other_repo = gh_next.clone();
    gh_other_repo.source.path =
        Some("https://github.com/acme/other/releases/download/v1.1.0/pkg.hpx".into());
    assert_eq!(compare_update(&gh_old, &gh_other_repo), "source_changed");

    let mut cdn_a = old.clone();
    cdn_a.source.path = Some("https://cdn.example/org-a/pkg-1.0.0.hpx".into());
    let mut cdn_b = same_origin.clone();
    cdn_b.source.path = Some("https://cdn.example/org-b/pkg-1.1.0.hpx".into());
    assert_eq!(compare_update(&cdn_a, &cdn_b), "source_changed");
}
