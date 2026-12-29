use harnix_desktop::plugin_cli::{approved, confirm_request};
use harnix_protocol::{ManageOp, PluginManageResp};
#[test]
fn noninteractive_never_silently_confirms() {
    assert!(!approved("actual", None, false));
    assert!(!approved("actual", Some("old"), false));
    assert!(approved("actual", Some("actual"), false));
}
#[test]
fn cli_uses_same_ticket() {
    let p = PluginManageResp {
        ticket: "ticket".into(),
        digest: "expected".into(),
        ..Default::default()
    };
    let r = confirm_request("/a", "one", &p);
    assert_eq!(r.ticket, p.ticket);
    assert_eq!(r.digest, p.digest);
    assert_eq!(r.op, ManageOp::Confirm as i32)
}
#[test]
fn missing_workspace_exits_before_desktop() {
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_harnix"))
        .args(["plugin", "list"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("--workspace"));
}
#[test]
fn author_help_lists_offline_commands() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_harnix"))
        .args(["plugin", "help"])
        .output()
        .unwrap();
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success()
            && help.contains("new")
            && help.contains("check")
            && help.contains("pack")
            && help.contains("--trust-key")
            && help.contains("update --check")
    )
}
#[test]
fn cli_request_ids_are_unique() {
    let mut ids = std::collections::BTreeSet::new();
    for _ in 0..16 {
        assert!(ids.insert(harnix_desktop::plugin_cli::next_request_id()));
    }
}
