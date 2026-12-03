use core_contracts::plugin_descriptor::LogicalPluginDescriptor;
use core_plugin_catalog::BUILTIN_PLUGINS;

pub const DESCRIPTOR: &LogicalPluginDescriptor = &BUILTIN_PLUGINS[32];
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
