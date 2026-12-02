use codeagent_plugin_model_custom::{DESCRIPTOR, PLUGIN_ID};

#[test]
fn descriptor_matches_logical_plugin_contract() {
    assert_eq!(PLUGIN_ID, "model_custom");
    assert_eq!(DESCRIPTOR.domain, "model-management");
    assert_eq!(DESCRIPTOR.crate_name, Some("codeagent_plugin_model_custom"));
    assert!(DESCRIPTOR.delivered);
}
