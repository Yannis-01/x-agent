//! 插件在 Core 插件清单中的登记。
use codeagent_plugin_lightweight_memory_monitor::{DESCRIPTOR, PLUGIN_ID};

/// SDV for the catalog registration
/// # Brief
/// Read the descriptor resolved from the generated catalog and compare every field.
#[test]
fn sdv_descriptor_is_delivered_in_observability_domain() {
    assert_eq!("lightweight_memory_monitor", PLUGIN_ID);
    assert!(DESCRIPTOR.delivered);
    assert_eq!("observability", DESCRIPTOR.domain);
    assert_eq!(
        Some("codeagent_plugin_lightweight_memory_monitor"),
        DESCRIPTOR.crate_name
    );
    assert_eq!(
        "crates/core/plugins/observability/lightweight-memory-monitor",
        DESCRIPTOR.directory
    );
}
