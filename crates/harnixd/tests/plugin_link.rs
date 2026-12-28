#[path = "support/versioned.rs"]
mod fixture;
use fixture::*;
use harnixd::plugins::{PluginHost, RequestContext, approval::ChangePreview, switch::SwitchPlan};
use std::{fs, path::PathBuf};
struct Demo {
    _home: tempfile::TempDir,
    h: PluginHost,
    a: RequestContext,
    b: RequestContext,
    dir: PathBuf,
}
impl Demo {
    fn new() -> Self {
        let t = tempfile::tempdir().unwrap();
        let h = PluginHost::open(t.path()).unwrap();
        let a = ctx(&t.path().join("A"));
        let b = ctx(&t.path().join("B"));
        let dir = t.path().join("mutable");
        package(&dir, "1.0.0");
        fs::write(dir.join("rust.scm"), "(identifier) @function").unwrap();
        let manifest = dir.join("harnix-plugin.json");
        let mut m: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        m["contributions"]["highlights"] = serde_json::json!({"rust":"rust.scm"});
        fs::write(&manifest, m.to_string()).unwrap();
        h.set_import_proof("local".into());
        let release = register(&h, &b, "1.0.0");
        h.switch_batch(&b, SwitchPlan::select(&h, &b, &release).unwrap())
            .unwrap();
        Self {
            _home: t,
            h,
            a,
            b,
            dir,
        }
    }
    fn commit(&mut self, p: ChangePreview) {
        self.a.catalog_revision = self
            .h
            .confirm_change(
                &self.a,
                &p.ticket,
                &format!("request-{}", self.a.catalog_revision),
            )
            .unwrap();
    }
    fn start(&mut self) {
        self.commit(self.h.preview_development(&self.a, true).unwrap());
        self.commit(self.h.preview_link(&self.a, &self.dir, "local").unwrap());
    }
    fn instance(&self, c: &RequestContext) -> String {
        self.h.snapshot(&c.workspace_root).instances["acme.review"]
            .reference
            .instance_id
            .clone()
    }
}
#[test]
fn link_requires_dev_mode() {
    let d = Demo::new();
    assert!(d.h.preview_link(&d.a, &d.dir, "local").is_err());
    assert!(!d.h.store().batch(&d.a.workspace_root).unwrap().development)
}
#[test]
fn reload_bad_query_keeps_old() {
    let mut d = Demo::new();
    d.start();
    let old = d.instance(&d.a);
    fs::write(d.dir.join("rust.scm"), "(no_such_node) @bad").unwrap();
    assert!(d.h.preview_reload(&d.a, "acme.review").is_err());
    assert_eq!(d.instance(&d.a), old);
}
#[test]
fn reload_rejects_late_callback() {
    let mut d = Demo::new();
    let release = d.instance(&d.b);
    d.start();
    let old = d.instance(&d.a);
    let token =
        d.h.scopes()
            .cancel_token(&d.a.workspace_root, &old)
            .unwrap();
    fs::write(d.dir.join("commands/check.md"), "new template").unwrap();
    let p = d.h.preview_reload(&d.a, "acme.review").unwrap();
    assert_eq!(d.instance(&d.a), old);
    d.commit(p);
    assert!(token.load(std::sync::atomic::Ordering::Acquire));
    assert_ne!(d.instance(&d.a), old);
    assert_eq!(d.instance(&d.b), release);
}
#[test]
fn exit_dev_stops_link() {
    let mut d = Demo::new();
    d.start();
    d.commit(d.h.preview_development(&d.a, false).unwrap());
    assert!(d.h.snapshot(&d.a.workspace_root).instances.is_empty());
    assert!(d.h.preview_reload(&d.a, "acme.review").is_err());
    let old = SwitchPlan::rollback(&d.h, &d.a).unwrap();
    assert!(d.h.switch_batch(&d.a, old).is_err());
}
#[test]
fn reload_new_capability_needs_confirmation() {
    let mut d = Demo::new();
    d.start();
    let old = d.instance(&d.a);
    let manifest = d.dir.join("harnix-plugin.json");
    let mut m: serde_json::Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    m["capabilities"] =
        serde_json::json!([{"resource":"vcs","action":"read","scope":["workspace/**"]}]);
    fs::write(&manifest, m.to_string()).unwrap();
    let p = d.h.preview_reload(&d.a, "acme.review").unwrap();
    assert_eq!(p.detail["changes"][0]["capabilities"][0]["resource"], "vcs");
    assert_eq!(old, d.instance(&d.a));
    d.commit(p);
    assert!(
        d.h.store()
            .batch(&d.a.workspace_root)
            .unwrap()
            .grants
            .grants
            .is_empty()
    )
}
