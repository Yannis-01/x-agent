/// 环境变量管理插件的内置目录描述。
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("environment_management")
        .expect("environment_management is a built-in plugin");
/// 环境变量管理插件的逻辑标识。
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
