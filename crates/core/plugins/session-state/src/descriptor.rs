/// 逻辑身份与宿主生成的插件目录保持一致。
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("session_state").expect("session_state is a built-in plugin");
/// 会话状态服务的插件标识。
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
