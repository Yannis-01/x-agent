//! 存储模块在 Core 插件清单中拥有独立的逻辑身份。

use core_contracts::plugin_descriptor::LogicalPluginDescriptor;

/// 由 Core 逻辑插件清单生成的描述符。
pub const DESCRIPTOR: &LogicalPluginDescriptor =
    core_plugin_catalog::find("storage").expect("storage is a built-in plugin");
/// 存储插件稳定的逻辑标识。
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
