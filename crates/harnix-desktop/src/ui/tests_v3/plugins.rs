use super::state;
use crate::ui::plugins::PluginUi;
use harnix_protocol::PluginCatalogResp;
fn catalog(revision: u64) -> PluginCatalogResp {
    PluginCatalogResp {
        revision,
        ..Default::default()
    }
}
#[test]
fn late_catalog() {
    let mut s = state();
    s.agent_prompt_input.text = "保留草稿".into();
    s.plugins.bind(2, "/b");
    assert!(s.plugins.accept_catalog(2, "/b", catalog(4)));
    assert!(!s.plugins.accept_catalog(1, "/a", catalog(99)));
    assert!(!s.plugins.accept_catalog(2, "/a", catalog(99)));
    assert!(!s.plugins.accept_catalog(2, "/b", catalog(3)));
    assert_eq!(s.plugins.catalog.revision, 4);
    assert_eq!(s.agent_prompt_input.text, "保留草稿");
}
#[test]
fn reconnect_resets_revision() {
    let mut ui = PluginUi::default();
    ui.bind(1, "/a");
    assert!(ui.accept_catalog(1, "/a", catalog(42)));
    ui.bind(2, "/a");
    assert!(ui.accept_catalog(2, "/a", catalog(1)));
    assert!(!ui.accept_catalog(1, "/a", catalog(43)));
    assert_eq!(ui.catalog.revision, 1);
}
