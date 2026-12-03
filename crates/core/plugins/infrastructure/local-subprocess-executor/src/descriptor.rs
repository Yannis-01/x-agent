//! Logical plugin identity; the provider service name remains owned by subprocess-contracts.
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    &core_plugin_catalog::BUILTIN_PLUGINS[35];
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
