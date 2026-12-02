use codeagent_plugin_model_selection::{DESCRIPTOR, PLUGIN_ID};

#[test]
fn descriptor_matches_logical_plugin_contract() {
    assert_eq!(PLUGIN_ID, "model_selection");
    assert_eq!(DESCRIPTOR.domain, "model-management");
    assert_eq!(
        DESCRIPTOR.crate_name,
        Some("codeagent_plugin_model_selection")
    );
    assert!(DESCRIPTOR.delivered);
}
