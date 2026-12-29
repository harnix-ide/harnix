use harnixd::plugins::{
    author::{check_dir, create_template, pack_dir},
    import::Importer,
    source::SourceSpec,
    verify::VerifyPolicy,
};
use std::fs;
#[test]
fn new_check_pack_round_trip() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("pkg");
    create_template(&dir, "acme.notes").unwrap();
    assert!(create_template(&dir, "acme.notes").is_err());
    assert!(check_dir(&dir).unwrap().is_empty());
    let output = t.path().join("notes.hpx");
    let digest = pack_dir(&dir, &output).unwrap();
    let i = Importer::new(t.path().join("private"));
    let selected = i
        .discover(&SourceSpec::Archive(output.clone()))
        .unwrap()
        .remove(0);
    let staged = i
        .stage_candidate(&selected, &VerifyPolicy::third_party(""))
        .unwrap();
    assert_eq!(digest, staged.verified.package.package_ref.content_sha256);
    assert!(pack_dir(&dir, &output).is_err());
    assert!(pack_dir(&dir, &dir.join("nested.hpx")).is_err());
}
#[test]
fn pack_is_reproducible() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("pkg");
    create_template(&dir, "acme.notes").unwrap();
    let a = t.path().join("a.hpx");
    let b = t.path().join("b.hpx");
    fs::write(dir.join("commands/z.md"), "z").unwrap();
    fs::write(dir.join("commands/a.md"), "a").unwrap();
    pack_dir(&dir, &a).unwrap();
    fs::write(dir.join("commands/a.md"), "a").unwrap();
    fs::write(dir.join("commands/z.md"), "z").unwrap();
    fs::write(dir.join(".env"), "hidden secret").unwrap();
    fs::write(dir.join("extra.txt"), "random").unwrap();
    pack_dir(&dir, &b).unwrap();
    assert_eq!(fs::read(a).unwrap(), fs::read(b).unwrap());
}
#[test]
fn check_matches_install() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("pkg");
    create_template(&dir, "acme.notes").unwrap();
    fs::write(dir.join("harnix-plugin.json"), "{}").unwrap();
    let i = Importer::new(t.path().join("private"));
    let c = i
        .discover(&SourceSpec::Directory(dir.clone()))
        .unwrap()
        .remove(0);
    let e = i
        .stage_candidate(&c, &VerifyPolicy::third_party(""))
        .unwrap_err();
    assert_eq!(check_dir(&dir).unwrap()[0].code, e.code)
}
#[test]
fn no_activation_or_side_effect() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("pkg");
    create_template(&dir, "acme.notes").unwrap();
    let file = dir.join("harnix-plugin.json");
    let mut m: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    m["contributions"]["hooks"] = "hooks.json".into();
    fs::write(&file, m.to_string()).unwrap();
    fs::write(dir.join("hooks.json"), "{}").unwrap();
    assert!(!check_dir(&dir).unwrap().is_empty());
    assert!(pack_dir(&dir, &t.path().join("bad.hpx")).is_err());
    assert_eq!(fs::read_dir(t.path()).unwrap().count(), 1);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../outside", dir.join("link")).unwrap();
        assert!(check_dir(&dir).is_err())
    }
}

#[test]
fn check_reports_actual_manifest_and_field() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("pkg");
    create_template(&dir, "acme.notes").unwrap();
    let file = dir.join("harnix-plugin.json");
    let mut m: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    m["schema_version"] = 999.into();
    fs::create_dir(dir.join(".harnix-plugin")).unwrap();
    fs::rename(file, dir.join(".harnix-plugin/plugin.json")).unwrap();
    fs::write(dir.join(".harnix-plugin/plugin.json"), m.to_string()).unwrap();
    let d = check_dir(&dir).unwrap();
    assert!(std::path::Path::new(&d[0].file).ends_with(".harnix-plugin/plugin.json"));
    assert_eq!(d[0].field, "schema_version");
}
