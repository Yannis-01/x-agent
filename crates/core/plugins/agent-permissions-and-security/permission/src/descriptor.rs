//! 逻辑插件标识。
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    &core_plugin_catalog::find("permission").expect("permission is a built-in plugin");
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
