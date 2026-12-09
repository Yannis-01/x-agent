//! 逻辑插件身份；Cordis 组件的 Service 名不是额外的插件 ID。

/// 目录型 Agent 插件管理这个逻辑插件的描述符，来自由插件清单生成的目录。
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("plugin_management").expect("plugin_management is a built-in plugin");

/// 逻辑插件的编号，与插件清单里的 `plugin_id` 相同。
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
