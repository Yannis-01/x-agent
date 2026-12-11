//! 逻辑插件身份；Cordis 组件的 Service 名不是额外的插件 ID。
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("tool_mcp_resources")
        .expect("tool_mcp_resources is a built-in plugin");
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
