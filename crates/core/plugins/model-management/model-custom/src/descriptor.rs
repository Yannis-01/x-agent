use core_contracts::plugin_descriptor::{BUILTIN_PLUGINS, LogicalPluginDescriptor};

pub const DESCRIPTOR: &LogicalPluginDescriptor = &BUILTIN_PLUGINS[30];
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
