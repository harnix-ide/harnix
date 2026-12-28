use harnix_plugin::*;
#[test]
fn migrate_v1_once() {
    let old = include_bytes!("fixtures/plugins.lock.json");
    let l = decode_ledger(old).unwrap();
    assert_eq!(l.schema_version, 2);
    assert_eq!(decode_ledger(&encode_ledger(&l).unwrap()).unwrap(), l);
    assert_eq!(l, decode_ledger(old).unwrap());
    assert_eq!(l.records.len(), 1);
    assert!(
        decode_ledger(br#"{"schema_version":2,"revision":1,"records":{},"records":{}}"#).is_err()
    );
    let mut bad = l.clone();
    bad.records
        .values_mut()
        .next()
        .unwrap()
        .dependencies
        .insert("other.pkg".into(), "missing".into());
    assert!(encode_ledger(&bad).is_err());
    let mut dup = l.clone();
    dup.records
        .insert("copy".into(), l.records.values().next().unwrap().clone());
    assert!(encode_ledger(&dup).is_err());
}
#[test]
fn same_bytes_separate_trust() {
    let mut a = decode_ledger(include_bytes!("fixtures/plugins.lock.json"))
        .unwrap()
        .records
        .into_values()
        .next()
        .unwrap();
    let original = a.key();
    a.installed_ms += 1;
    assert_eq!(original, a.key());
    a.package.source = "registry:https://example.net".into();
    assert_ne!(original, a.key());
}
