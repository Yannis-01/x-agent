//! Logical plugin identity; Cordis component service names are not additional plugin IDs.
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    &core_contracts::plugin_descriptor::BUILTIN_PLUGINS[22];
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
