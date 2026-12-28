#![allow(dead_code)]
use harnixd::plugins::{
    PluginHost, RequestContext,
    import::{Importer, StagedPackage},
};
use std::{fs, path::Path};
pub fn ctx(root: &Path) -> RequestContext {
    fs::create_dir_all(root).unwrap();
    RequestContext {
        user_id: "alice".into(),
        client_id: 1,
        workspace_root: root.canonicalize().unwrap(),
        catalog_revision: 0,
        control_generation: 0,
    }
}
pub fn package(dir: &Path, version: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("harnix-plugin.json"), format!(r#"{{"schema_version":1,"id":"acme.review","version":"{version}","api_version":"^1.0","name":"Review","capabilities":[],"contributions":{{"commands":["commands/"]}}}}"#)).unwrap();
    fs::create_dir_all(dir.join("commands")).unwrap();
    fs::write(
        dir.join("commands/check.md"),
        format!("review {version} $ARGUMENTS"),
    )
    .unwrap();
}
pub fn stage(host: &PluginHost, c: &RequestContext, version: &str) -> StagedPackage {
    let path = host.store().home().join("source");
    package(&path, version);
    let imp = Importer::new(host.store().staging_dir());
    let p = imp.preview(c, &path).unwrap();
    imp.confirm(c, &p.ticket).unwrap()
}
pub fn register(host: &PluginHost, c: &RequestContext, version: &str) -> String {
    let s = stage(host, c, version);
    let r = s.install_record().unwrap();
    host.store()
        .register(s, r, host.store().read_ledger().unwrap().revision)
        .unwrap()
}
