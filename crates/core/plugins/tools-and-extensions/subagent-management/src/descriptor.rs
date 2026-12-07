//! 逻辑插件身份；Cordis 组件的 Service 名不是额外的插件 ID。
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("subagent_management")
        .expect("subagent_management is a built-in plugin");
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
