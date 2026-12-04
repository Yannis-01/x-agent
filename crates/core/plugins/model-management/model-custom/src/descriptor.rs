use core_contracts::plugin_descriptor::LogicalPluginDescriptor;

pub const DESCRIPTOR: &LogicalPluginDescriptor =
    core_plugin_catalog::find("model_custom").expect("model_custom is a built-in plugin");
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
