#[path = "support/versioned.rs"]
mod fixture;
use fixture::*;
use harnixd::plugins::{PluginHost, RequestContext, switch::SwitchPlan};
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::json;
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
struct Fixture {
    home: tempfile::TempDir,
    host: PluginHost,
    a: RequestContext,
    one: String,
    key: Ed25519KeyPair,
}
fn setup() -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let a = ctx(&home.path().join("A"));
    let key = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
    fs::create_dir_all(home.path().join("plugins")).unwrap();
    fs::write(
        home.path().join("plugins/trust.json"),
        json!({"rule_key":key.public_key().as_ref()}).to_string(),
    )
    .unwrap();
    let host = PluginHost::open(home.path()).unwrap();
    let one = register(&host, &a, "1.0.0");
    Fixture {
        home,
        host,
        a,
        one,
        key,
    }
}
impl Fixture {
    fn rules(&self, n: u64, block: bool) -> Vec<u8> {
        let r = self.host.store().read_ledger().unwrap().records[&self.one].clone();
        let rules = vec![json!({"id":"acme.review","digest":r.package.content_sha256})];
        let (block, release) = if block {
            (rules, vec![])
        } else {
            (vec![], rules)
        };
        let payload = serde_json::to_vec(
            &json!({"version":n,"issued_ms":1,"expires_ms":100,"block":block,"release":release}),
        )
        .unwrap();
        let sig = self.key.sign(&payload);
        serde_json::to_vec(&json!({"payload":payload,"signature":sig.as_ref()})).unwrap()
    }
    fn preview(&self) -> String {
        self.host
            .prepare_change(
                &self.a,
                SwitchPlan::select(&self.host, &self.a, &self.one).unwrap(),
            )
            .unwrap()
            .ticket
    }
}
#[test]
fn old_approval_after_handoff() {
    let f = setup();
    let epoch = Arc::new(AtomicU64::new(0));
    let e = epoch.clone();
    f.host.bind_access_hooks(
        Arc::new(|_, _| {}),
        Arc::new(move |_| e.load(Ordering::Acquire)),
    );
    let ticket = f.preview();
    epoch.store(2, Ordering::Release);
    assert!(f.host.confirm_change(&f.a, &ticket, "req").is_err());
    assert!(f.host.snapshot(&f.a.workspace_root).instances.is_empty());
}
#[test]
fn owner_changed_after_preview() {
    let f = setup();
    let ticket = f.preview();
    let path = f.host.store().lock_path();
    let mut data: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    data["records"][&f.one]["owner_id"] = "other".into();
    fs::write(path, data.to_string()).unwrap();
    assert!(f.host.confirm_change(&f.a, &ticket, "req").is_err());
}
#[test]
fn duplicate_confirm_once() {
    let f = setup();
    let t = f.preview();
    assert_eq!(f.host.confirm_change(&f.a, &t, "same").unwrap(), 1);
    assert_eq!(f.host.confirm_change(&f.a, &t, "same").unwrap(), 1);
    assert!(f.host.confirm_change(&f.a, "other", "same").is_err());
    assert!(f.host.confirm_change(&f.a, &t, "second").is_err());
    assert_eq!(f.host.store().batch(&f.a.workspace_root).unwrap().number, 1)
}
#[test]
fn revoke_wins_switch() {
    let f = setup();
    let token = f.preview();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|s| {
        let join = s.spawn(|| {
            barrier.wait();
            f.host.confirm_change(&f.a, &token, "attempt")
        });
        f.host.accept_rules(&f.rules(1, true), 10).unwrap();
        barrier.wait();
        assert!(join.join().unwrap().is_err());
    });
    assert!(f.host.snapshot(&f.a.workspace_root).instances.is_empty())
}
#[test]
fn blocked_after_restart() {
    let f = setup();
    f.host.confirm_change(&f.a, &f.preview(), "start").unwrap();
    let before = f.host.snapshot(&f.a.workspace_root).instances["acme.review"]
        .reference
        .instance_id
        .clone();
    let token = f
        .host
        .scopes()
        .cancel_token(&f.a.workspace_root, &before)
        .unwrap();
    f.host.accept_rules(&f.rules(1, true), 10).unwrap();
    assert!(token.load(Ordering::Acquire));
    assert!(f.host.snapshot(&f.a.workspace_root).entries.is_empty());
    let h = PluginHost::open(f.home.path()).unwrap();
    assert!(h.snapshot(&f.a.workspace_root).entries.is_empty());
    h.accept_rules(&f.rules(2, false), 10).unwrap();
    let h = PluginHost::open(f.home.path()).unwrap();
    assert!(h.snapshot(&f.a.workspace_root).entries.is_empty())
}
#[test]
fn expired_feed_preserves_block() {
    let f = setup();
    f.host.accept_rules(&f.rules(2, true), 10).unwrap();
    assert!(f.host.accept_rules(&f.rules(1, false), 10).is_err());
    assert!(f.host.accept_rules(&f.rules(3, false), 100).is_err());
    let mut bad: serde_json::Value = serde_json::from_slice(&f.rules(3, false)).unwrap();
    bad["signature"][0] = (bad["signature"][0].as_u64().unwrap() ^ 1).into();
    assert!(
        f.host
            .accept_rules(&serde_json::to_vec(&bad).unwrap(), 10)
            .is_err()
    );
    assert!(
        f.host
            .switch_batch(&f.a, SwitchPlan::select(&f.host, &f.a, &f.one).unwrap())
            .is_err()
    );
}
#[test]
fn stage_waits_for_confirmation() {
    let f = setup();
    let s = stage(&f.host, &f.a, "1.1.0");
    let preview = f.host.prepare_install(&f.a, s).unwrap();
    assert_eq!(f.host.store().read_ledger().unwrap().records.len(), 1);
    f.host
        .confirm_change(&f.a, &preview.ticket, "install")
        .unwrap();
    assert_eq!(f.host.store().read_ledger().unwrap().records.len(), 2);
}
#[test]
fn same_content_signatures_are_independent() {
    use harnixd::plugins::{
        import::Importer,
        source::SourceSpec,
        verify::{SIGNATURE_FILE, VerifyPolicy, content_digest, signature_payload, verify_package},
    };
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("pkg");
    package(&dir, "1.0.0");
    let key = Ed25519KeyPair::from_seed_unchecked(&[9; 32]).unwrap();
    fs::create_dir_all(t.path().join("plugins")).unwrap();
    fs::write(
        t.path().join("plugins/trust.json"),
        json!({"publishers":{"acme":key.public_key().as_ref()}}).to_string(),
    )
    .unwrap();
    let h = PluginHost::open(t.path()).unwrap();
    let i = Importer::new(h.store().staging_dir());
    let a = verify_package(&dir, &VerifyPolicy::third_party("test")).unwrap();
    let signature = key.sign(&signature_payload(
        "acme.review",
        "1.0.0",
        &content_digest(&a.files),
    ));
    let signature_hex = signature
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    fs::write(
        dir.join(SIGNATURE_FILE),
        json!({"publisher":"acme","signature_hex":signature_hex}).to_string(),
    )
    .unwrap();
    let policy = h.store().policy.verification("acme.review", "");
    let candidate = i
        .discover(&SourceSpec::Directory(dir.clone()))
        .unwrap()
        .remove(0);
    let staged = i.stage_candidate(&candidate, &policy).unwrap();
    let r = staged.install_record().unwrap();
    h.store().register(staged, r.clone(), 0).unwrap();
    fs::remove_file(dir.join(SIGNATURE_FILE)).unwrap();
    let staged = i.stage_candidate(&candidate, &policy).unwrap();
    let unsigned = staged.install_record().unwrap();
    h.store().register(staged, unsigned.clone(), 1).unwrap();
    assert_eq!(
        h.store().verify_record(&r, 0).unwrap().signature_status,
        "verified:acme"
    );
    assert_eq!(
        h.store()
            .verify_record(&unsigned, 0)
            .unwrap()
            .signature_status,
        "none"
    );
    let mut bad = r;
    bad.signature = None;
    assert!(h.store().verify_record(&bad, 0).is_err());
}

#[test]
fn revocation_only_suspends_affected_dependency_chain() {
    use harnixd::plugins::import::Importer;
    let mut f = setup();
    f.a.catalog_revision = f
        .host
        .confirm_change(&f.a, &f.preview(), "initial")
        .unwrap();
    let importer = Importer::new(f.host.store().staging_dir());
    for (id, dep) in [
        ("acme.consumer", Some("acme.review")),
        ("acme.child", Some("acme.consumer")),
        ("acme.separate", None),
    ] {
        let dir = f.home.path().join(id);
        package(&dir, "1.0.0");
        let file = dir.join("harnix-plugin.json");
        let mut m: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        m["id"] = id.into();
        if let Some(dep) = dep {
            m["dependencies"] = json!([{"id": dep, "version": "^1"}]);
        }
        fs::write(file, m.to_string()).unwrap();
        let p = importer.preview(&f.a, &dir).unwrap();
        let staged = importer.confirm(&f.a, &p.ticket).unwrap();
        let ticket = f.host.prepare_install(&f.a, staged).unwrap().ticket;
        f.a.catalog_revision = f.host.confirm_change(&f.a, &ticket, id).unwrap();
    }
    let root = &f.a.workspace_root;
    let before = f.host.snapshot(root);
    assert_eq!(before.resources.len(), 4);
    f.host.accept_rules(&f.rules(1, true), 10).unwrap();
    let after = f.host.snapshot(root);
    assert_eq!(after.resources.len(), 1);
    assert_eq!(
        after.instances["acme.separate"].reference,
        before.instances["acme.separate"].reference
    );
    assert_eq!(
        after
            .packages
            .iter()
            .filter(|p| p.state == "Suspended")
            .count(),
        3
    );
    assert!(f.host.check_running(root, "acme.consumer").is_err());
    assert!(f.host.check_running(root, "acme.separate").is_ok());
    let restored = PluginHost::open(f.home.path()).unwrap();
    assert_eq!(restored.snapshot(root).resources.len(), 1);
    restored.accept_rules(&f.rules(2, false), 10).unwrap();
    let mut a = f.a.clone();
    a.catalog_revision = restored.snapshot(root).revision;
    let mut plan = SwitchPlan::select(&restored, &a, &f.one).unwrap();
    plan.refresh.insert("acme.review".into());
    let preview = restored.prepare_change(&a, plan).unwrap();
    restored
        .confirm_change(&a, &preview.ticket, "resume")
        .unwrap();
    let resumed = restored.snapshot(root);
    assert_eq!(resumed.resources.len(), 4);
    for inst in resumed.instances.values() {
        assert!(
            restored
                .scopes()
                .cancel_token(root, &inst.reference.instance_id)
                .is_some(),
            "missing cancel token for {}",
            inst.package.id
        );
    }
}

#[test]
fn duplicate_key_policy_rejected() {
    let f = setup();
    let dup_payload =
        br#"{"version":1,"version":1,"issued_ms":1,"expires_ms":100,"block":[],"release":[]}"#;
    let sig = f.key.sign(dup_payload);
    let signed =
        serde_json::to_vec(&json!({"payload":dup_payload.as_slice(),"signature":sig.as_ref()}))
            .unwrap();
    assert_eq!(
        f.host.accept_rules(&signed, 10).unwrap_err().code,
        "INVALID_POLICY"
    );

    let ok_payload = br#"{"version":1,"issued_ms":1,"expires_ms":100,"block":[],"release":[]}"#;
    let ok_sig = f.key.sign(ok_payload);
    let p_json = serde_json::to_string(&ok_payload.to_vec()).unwrap();
    let s_json = serde_json::to_string(&ok_sig.as_ref().to_vec()).unwrap();
    let dup_outer = format!(r#"{{"payload":{p_json},"payload":{p_json},"signature":{s_json}}}"#);
    assert_eq!(
        f.host
            .accept_rules(dup_outer.as_bytes(), 10)
            .unwrap_err()
            .code,
        "INVALID_POLICY"
    );
    let trust_dup = tempfile::tempdir().unwrap();
    fs::create_dir_all(trust_dup.path().join("plugins")).unwrap();
    fs::write(
        trust_dup.path().join("plugins/trust.json"),
        r#"{"require_signature":true,"require_signature":false}"#,
    )
    .unwrap();
    assert_eq!(
        PluginHost::open(trust_dup.path()).err().unwrap().code,
        "INVALID_POLICY"
    );
}
