//! 插件身份与清单的一致性。

use codeagent_plugin_execution_plans::{DESCRIPTOR, PLUGIN_ID};
use cordis_plugin_sdk::Plugin;

#[test]
fn the_plugin_identity_matches_the_manifest() {
    assert_eq!(PLUGIN_ID, "execution_plans");
    assert_eq!(DESCRIPTOR.domain, "execution-and-scheduling");
    assert_eq!(
        DESCRIPTOR.crate_name.as_deref(),
        Some("codeagent_plugin_execution_plans")
    );
    assert!(codeagent_plugin_execution_plans::ExecutionPlansPlugin.name() == PLUGIN_ID);
}
