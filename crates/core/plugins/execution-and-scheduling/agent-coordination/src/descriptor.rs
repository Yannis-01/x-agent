//! 逻辑插件身份；Cordis 组件的 Service 名不是额外的插件 ID。

/// 本插件在 Core 插件清单里的描述符（领域、目录、crate 名、交付状态）。
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("agent_coordination")
        .expect("agent_coordination is a built-in plugin");
/// 稳定的逻辑插件 ID，同时也是 `package.metadata.codeagent.plugin_id`。
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
