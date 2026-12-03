//! Logical plugin identity; Cordis component service names are not additional plugin IDs.
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    &core_plugin_catalog::find("extension_management")
        .expect("extension_management is a built-in plugin");
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
