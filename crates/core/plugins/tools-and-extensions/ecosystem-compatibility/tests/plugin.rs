//! 逻辑插件身份与 Cordis 组件契约。

use codeagent_plugin_ecosystem_compatibility::{
    COMPONENT_ID, DESCRIPTOR, Factory, LOG_TARGET, PLUGIN_ID,
};

#[test]
fn descriptor_owns_the_codeagent_extension_sidecar_component() {
    assert_eq!(PLUGIN_ID, "ecosystem_compatibility");
    assert_eq!(
        DESCRIPTOR.crate_name,
        Some("codeagent_plugin_ecosystem_compatibility")
    );
    assert!(DESCRIPTOR.delivered);
    assert_eq!(Factory.descriptor().plugin_id, PLUGIN_ID);
    assert_eq!(COMPONENT_ID, "codeagent-extension-sidecar");
    assert_eq!(LOG_TARGET, "codeagent_extension_sidecar");
}
