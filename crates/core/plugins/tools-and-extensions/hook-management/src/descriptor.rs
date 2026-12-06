//! Independent declarative hook plugin identity.
use core_contracts::plugin_descriptor::LogicalPluginDescriptor;
use core_plugin_catalog::BUILTIN_PLUGINS;
pub const PLUGIN_ID: &str = "hook_management";
/// Resolved by id so catalog growth or reordering cannot silently point at another plugin.
pub const DESCRIPTOR: &LogicalPluginDescriptor = find_descriptor(PLUGIN_ID);
const fn find_descriptor(id: &str) -> &'static LogicalPluginDescriptor {
    let mut index = 0;
    while index < BUILTIN_PLUGINS.len() {
        if same_text(BUILTIN_PLUGINS[index].plugin_id, id) {
            return &BUILTIN_PLUGINS[index];
        }
        index += 1;
    }
    panic!("plugin missing from generated catalog")
}
const fn same_text(left: &str, right: &str) -> bool {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0;
    while index < left.len() {
        if left[index] != right[index] {
            return false;
        }
        index += 1;
    }
    true
}
