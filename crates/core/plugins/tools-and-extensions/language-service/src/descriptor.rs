//! 逻辑插件身份；Cordis 组件的 Service 名不是额外的插件 ID。

/// 语言服务宿主在 Core 插件清单里的描述符。
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("language_service").expect("language_service is a built-in plugin");
/// 逻辑插件的标识，与清单里登记的名称一致。
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
