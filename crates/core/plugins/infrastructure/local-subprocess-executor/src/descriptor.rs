//! Logical plugin identity; the provider service name remains owned by core-services.
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    &core_contracts::plugin_descriptor::BUILTIN_PLUGINS[28];
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
