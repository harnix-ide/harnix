#[path = "support/versioned.rs"]
mod fixture;
use fixture::package;
use harnixd::plugins::{
    import::{ImportLimits, Importer},
    source::{SourceSpec, archive::extract_package},
    verify::VerifyPolicy,
};
use std::{fs, path::Path};

fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::fast(),
    ));
    for (name, data) in files {
        let mut h = tar::Header::new_ustar();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        h.set_cksum();
        builder.append(&h, *data).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}
fn unpack(b: &[u8], root: &Path) -> bool {
    extract_package(&mut &b[..], root, &ImportLimits::default()).is_ok()
}
#[test]
fn only_selected_package() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("repo");
    let dir = root.join("plugins/a");
    package(&dir, "1.0.0");
    package(&root.join("plugins/b"), "1.1.0");
    package(&root.join("plugins/broken"), "bad");
    let importer = Importer::new(t.path().join("staging"));
    for src in [&root, &root.join("plugins")] {
        let list = importer
            .discover(&SourceSpec::Directory(src.clone()))
            .unwrap();
        assert_eq!(list.len(), 3);
        assert!(list[2].summary.is_err());
        let pkg = importer
            .stage_candidate(&list[0], &VerifyPolicy::third_party(""))
            .unwrap();
        assert_eq!(pkg.verified.package.package_ref.version, "1.0.0");
        let file = t.path().join("review.hpx");
        fs::write(
            &file,
            archive(&[
                (
                    "harnix-plugin.json",
                    &fs::read(dir.join("harnix-plugin.json")).unwrap(),
                ),
                (
                    "commands/check.md",
                    &fs::read(dir.join("commands/check.md")).unwrap(),
                ),
            ]),
        )
        .unwrap();
        let a = importer.discover(&SourceSpec::Archive(file)).unwrap();
        let other = importer
            .stage_candidate(&a[0], &VerifyPolicy::third_party(""))
            .unwrap();
        let (p, q) = (
            pkg.install_record().unwrap(),
            other.install_record().unwrap(),
        );
        assert_eq!(p.package.content_sha256, q.package.content_sha256);
        assert_ne!(p.key(), q.key());
    }
    assert_eq!(fs::read_dir(t.path().join("staging")).unwrap().count(), 0);
}
#[test]
fn case_collision_rejected() {
    let t = tempfile::tempdir().unwrap();
    assert!(!unpack(
        &archive(&[("cmd/a", b"a"), ("CMD/A", b"b")]),
        t.path()
    ));
}
#[test]
fn links_and_escape_rejected() {
    for path in ["../escape", "/abs", "c:/evil", "foo\\bar", "a/../b"] {
        let t = tempfile::tempdir().unwrap();
        assert!(!unpack(&archive(&[(path, b"a")]), t.path()), "{path}");
    }
    #[cfg(unix)]
    {
        let t = tempfile::tempdir().unwrap();
        package(t.path(), "1.0.0");
        std::os::unix::fs::symlink("commands", t.path().join("linked")).unwrap();
        assert!(
            Importer::new(t.path().join("tmp"))
                .discover(&SourceSpec::Directory(t.path().into()))
                .is_err()
        );
    }
}

#[test]
fn pax_and_long_path_archive_supported() {
    let t = tempfile::tempdir().unwrap();
    let pkg = t.path().join("pkg");
    package(&pkg, "1.0.0");
    let long_rel = format!(
        "commands/{}/{}/review_command_with_long_name.md",
        "very_long_directory_segment_alpha_beta_gamma_delta",
        "nested_segment_one_two_three_four_five_six_seven"
    );
    assert!(long_rel.len() > 100);
    let archive_path = t.path().join("pax.tar.gz");
    {
        let out = fs::File::create(&archive_path).unwrap();
        let gz = flate2::write::GzEncoder::new(out, flate2::Compression::fast());
        let mut builder = tar::Builder::new(gz);
        builder
            .append_pax_extensions([("comment", b"p1b".as_slice())])
            .unwrap();
        let manifest = fs::read(pkg.join("harnix-plugin.json")).unwrap();
        let mut mh = tar::Header::new_gnu();
        mh.set_size(manifest.len() as u64);
        mh.set_mode(0o644);
        mh.set_cksum();
        builder
            .append_data(&mut mh, "harnix-plugin.json", manifest.as_slice())
            .unwrap();
        let cmd = fs::read(pkg.join("commands/check.md")).unwrap();
        let mut ch = tar::Header::new_gnu();
        ch.set_size(cmd.len() as u64);
        ch.set_mode(0o644);
        ch.set_cksum();
        builder
            .append_data(&mut ch, &long_rel, cmd.as_slice())
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap();
    }
    let importer = Importer::new(t.path().join("staging"));
    let items = importer
        .discover(&SourceSpec::Archive(archive_path))
        .unwrap();
    assert_eq!(items.len(), 1);
    let staged = importer
        .stage_candidate(&items[0], &VerifyPolicy::third_party(""))
        .unwrap();
    assert!(
        staged
            .verified
            .files
            .iter()
            .any(|f| f.fact.path == long_rel)
    );

    let sym_path = t.path().join("sym.tar.gz");
    {
        let out = fs::File::create(&sym_path).unwrap();
        let gz = flate2::write::GzEncoder::new(out, flate2::Compression::fast());
        let mut builder = tar::Builder::new(gz);
        let mut sh = tar::Header::new_gnu();
        sh.set_entry_type(tar::EntryType::Symlink);
        sh.set_size(0);
        sh.set_mode(0o777);
        sh.set_cksum();
        builder.append_link(&mut sh, "link", "../outside").unwrap();
        builder.into_inner().unwrap().finish().unwrap();
    }
    assert!(importer.discover(&SourceSpec::Archive(sym_path)).is_err());
}
#[test]
fn source_limits() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("plugins");
    let i = Importer::new(t.path().join("staging"));
    for n in 0..64 {
        package(&root.join(n.to_string()), "1.0.0")
    }
    assert_eq!(
        i.discover(&SourceSpec::Directory(root.clone()))
            .unwrap()
            .len(),
        64
    );
    package(&root.join("extra"), "1.0.0");
    assert!(i.discover(&SourceSpec::Directory(root)).is_err());
}
#[test]
fn git_ref_is_pinned() {
    use harnixd::plugins::source::git::parse_remote;
    assert_eq!(
        parse_remote("github:acme/review#v1", "").unwrap(),
        ("https://github.com/acme/review.git".into(), "v1".into())
    );
    for url in [
        "https://secret@host/repo",
        "file:///tmp/repo",
        "ext::cmd",
        "github:org/../bad",
    ] {
        assert!(parse_remote(url, "main").is_err())
    }
    assert!(parse_remote("https://example.org/repo", "--upload-pack").is_err());
}
#[test]
fn host_paths_require_proof_or_configured_root() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("allowed");
    package(&dir, "1.0.0");
    let h = harnixd::plugins::PluginHost::open(&t.path().join("home")).unwrap();
    h.set_import_proof("local".into());
    let spec = SourceSpec::Directory(dir.clone());
    assert!(h.discover_source(&spec, "").is_err());
    assert!(h.discover_source(&spec, "bad").is_err());
    assert_eq!(h.discover_source(&spec, "local").unwrap().len(), 1);
    fs::write(
        h.store().home().join("plugins/import-roots.json"),
        serde_json::to_vec(&[dir]).unwrap(),
    )
    .unwrap();
    assert_eq!(h.discover_source(&spec, "").unwrap().len(), 1);
    assert!(
        h.discover_source(&SourceSpec::Directory(t.path().to_owned()), "")
            .is_err()
    );
}
