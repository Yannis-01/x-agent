//! 从生成的 Core 插件目录取得 AgentKernel 的逻辑身份。

/// 引用生成目录中的描述符，使注册身份与 SSOT 目录保持一致；
/// 目录缺失本条目时在编译期失败（const 求值），不是运行期 panic。
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("agent_kernel").expect("agent_kernel is a built-in plugin");

/// 服务发布和插件查找共同使用的逻辑 ID。
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
