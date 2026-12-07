//! 逻辑插件身份；Cordis 组件的 Service 名不是额外的插件 ID。
/// 逻辑插件的描述，取自仓库的插件清单。
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("command_management")
        .expect("command_management is a built-in plugin");
/// 逻辑插件的编号。
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
