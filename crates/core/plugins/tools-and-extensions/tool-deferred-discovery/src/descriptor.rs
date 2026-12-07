//! Logical plugin identity; Cordis component service names are not additional plugin IDs.
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("tool_deferred_discovery")
        .expect("tool_deferred_discovery is a built-in plugin");
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
