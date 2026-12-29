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

fn sign_dir(dir: &std::path::Path, seed: u8) -> (String, Vec<u8>) {
    use harnixd::plugins::verify::{
        SIGNATURE_FILE, VerifyPolicy, content_digest, signature_payload, verify_package,
    };
    use ring::signature::{Ed25519KeyPair, KeyPair};
    let key = Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap();
    let v = verify_package(dir, &VerifyPolicy::third_party("author")).unwrap();
    let sig = key.sign(&signature_payload(
        &v.package.manifest.id,
        &v.package.manifest.version,
        &content_digest(&v.files),
    ));
    let hex: String = sig.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    fs::write(
        dir.join(SIGNATURE_FILE),
        serde_json::json!({"publisher":"acme","signature_hex":hex}).to_string(),
    )
    .unwrap();
    ("acme".into(), key.public_key().as_ref().to_vec())
}

#[test]
fn signed_package_check_and_pack_with_explicit_key() {
    use harnixd::plugins::author::{check_dir_with_keys, pack_dir_with_keys};
    use std::collections::BTreeMap;
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("pkg");
    create_template(&dir, "acme.notes").unwrap();
    let (pub_id, pub_key) = sign_dir(&dir, 11);
    assert!(!check_dir(&dir).unwrap().is_empty());
    assert!(pack_dir(&dir, &t.path().join("unsigned.hpx")).is_err());

    let keys = BTreeMap::from([(pub_id.clone(), pub_key.clone())]);
    assert!(check_dir_with_keys(&dir, &keys).unwrap().is_empty());
    let output = t.path().join("signed.hpx");
    let digest = pack_dir_with_keys(&dir, &output, &keys).unwrap();
    let i = Importer::new(t.path().join("private"));
    let selected = i.discover(&SourceSpec::Archive(output)).unwrap().remove(0);
    let mut policy = VerifyPolicy::third_party("test");
    policy.trusted_keys.insert(pub_id.clone(), pub_key);
    let staged = i.stage_candidate(&selected, &policy).unwrap();
    assert_eq!(digest, staged.verified.package.package_ref.content_sha256);
    assert_eq!(
        staged.verified.signature_status,
        format!("verified:{pub_id}")
    );
}

#[test]
fn pack_rejects_stale_signature_after_stripping_extra_file() {
    use harnixd::plugins::author::pack_dir_with_keys;
    use std::collections::BTreeMap;
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("pkg");
    create_template(&dir, "acme.notes").unwrap();
    fs::write(dir.join("extra.txt"), "not in manifest").unwrap();
    let (pub_id, pub_key) = sign_dir(&dir, 12);
    let keys = BTreeMap::from([(pub_id, pub_key)]);
    let output = t.path().join("stale.hpx");
    assert!(pack_dir_with_keys(&dir, &output, &keys).is_err());
    assert!(!output.exists());
}

#[test]
fn author_run_accepts_trust_key_before_out() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("pkg");
    create_template(&dir, "acme.notes").unwrap();
    let (pub_id, pub_key) = sign_dir(&dir, 13);
    let key_hex: String = pub_key.iter().map(|b| format!("{b:02x}")).collect();
    let ver = env!("CARGO_PKG_VERSION").to_string();
    let dir_s = dir.display().to_string();
    let trust = format!("{pub_id}={key_hex}");
    let out = t.path().join("ordered.hpx");
    let out_s = out.display().to_string();

    harnixd::plugins::author::run(&[
        ver.clone(),
        "check".into(),
        dir_s.clone(),
        "--trust-key".into(),
        trust.clone(),
    ])
    .unwrap();
    harnixd::plugins::author::run(&[
        ver.clone(),
        "pack".into(),
        dir_s.clone(),
        "--trust-key".into(),
        trust.clone(),
        "--out".into(),
        out_s.clone(),
    ])
    .unwrap();
    assert!(out.is_file());

    // 缺少 --out 或重复 --out 必须报错
    assert!(
        harnixd::plugins::author::run(&[
            ver.clone(),
            "pack".into(),
            dir_s.clone(),
            "--trust-key".into(),
            trust
        ])
        .is_err()
    );
    assert!(
        harnixd::plugins::author::run(&[
            ver,
            "pack".into(),
            dir_s,
            "--out".into(),
            t.path().join("a.hpx").display().to_string(),
            "--out".into(),
            t.path().join("b.hpx").display().to_string(),
        ])
        .is_err()
    );
}

#[test]
fn pack_preserves_skill_text_references_and_skips_hidden() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("pkg");
    create_template(&dir, "acme.notes").unwrap();
    let mpath = dir.join("harnix-plugin.json");
    let mut m: serde_json::Value = serde_json::from_slice(&fs::read(&mpath).unwrap()).unwrap();
    m["contributions"]["skills"] = serde_json::json!(["skills/"]);
    fs::write(&mpath, m.to_string()).unwrap();
    fs::create_dir_all(dir.join("skills/impact")).unwrap();
    fs::write(dir.join("skills/impact/SKILL.md"), "# Impact\n").unwrap();
    fs::write(dir.join("skills/impact/notes.txt"), "ref").unwrap();
    fs::write(dir.join("skills/impact/schema.json"), "{}").unwrap();
    fs::write(dir.join("skills/impact/.secret.txt"), "nope").unwrap();
    fs::write(dir.join("commands/notes.txt"), "ignored").unwrap();

    let output = t.path().join("skills.hpx");
    pack_dir(&dir, &output).unwrap();
    let i = Importer::new(t.path().join("private"));
    let c = i.discover(&SourceSpec::Archive(output)).unwrap().remove(0);
    let staged = i
        .stage_candidate(&c, &VerifyPolicy::third_party(""))
        .unwrap();
    let paths: Vec<&str> = staged
        .verified
        .files
        .iter()
        .map(|f| f.fact.path.as_str())
        .collect();
    assert!(paths.contains(&"skills/impact/SKILL.md"));
    assert!(paths.contains(&"skills/impact/notes.txt"));
    assert!(paths.contains(&"skills/impact/schema.json"));
    assert!(!paths.contains(&"skills/impact/.secret.txt"));
    assert!(!paths.contains(&"commands/notes.txt"));
}
