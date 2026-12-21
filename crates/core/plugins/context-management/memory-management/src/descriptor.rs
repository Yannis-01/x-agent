//! Logical plugin identity.

/// This plugin's entry in the Core plugin catalog.
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("memory_management").expect("memory_management is a built-in plugin");

/// This plugin's logical plugin ID.
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
