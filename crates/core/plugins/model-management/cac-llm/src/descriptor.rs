use core_contracts::plugin_descriptor::LogicalPluginDescriptor;

pub const DESCRIPTOR: &LogicalPluginDescriptor =
    core_plugin_catalog::find("cac_llm").expect("cac_llm is a built-in plugin");
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
