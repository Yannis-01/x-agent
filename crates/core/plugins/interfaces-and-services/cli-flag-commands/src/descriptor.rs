//! Logical identity of the independent Flag command group.

/// The generated Core descriptor for this plugin.
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    &core_contracts::plugin_descriptor::BUILTIN_PLUGINS[28];

/// Stable logical identity used by Core.
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
