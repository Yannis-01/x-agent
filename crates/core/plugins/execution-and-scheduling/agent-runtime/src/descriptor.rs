//! 从工作区插件目录取得执行插件的逻辑身份。
/// 引用生成目录中的描述符，使注册身份与目录保持一致。
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    &core_plugin_catalog::find("agent_runtime").expect("agent_runtime is a built-in plugin");
/// 服务发布和插件查找共同使用的逻辑 ID。
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
