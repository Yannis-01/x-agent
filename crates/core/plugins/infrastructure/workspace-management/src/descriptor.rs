//! Logical plugin identity; Cordis component service names are not additional plugin IDs.
/// 本插件的逻辑身份。
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("workspace_management")
        .expect("workspace_management is a built-in plugin");
/// 本插件的逻辑标识。
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
