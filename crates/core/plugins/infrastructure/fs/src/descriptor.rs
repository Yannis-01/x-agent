//! Logical plugin identity; Cordis component service names are not additional plugin IDs.
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    &core_plugin_catalog::BUILTIN_PLUGINS[28];
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
