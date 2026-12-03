//! 存储模块在 Core 插件清单中拥有独立的逻辑身份。

use core_contracts::plugin_descriptor::LogicalPluginDescriptor;
use core_plugin_catalog::BUILTIN_PLUGINS;

/// 由 Core 逻辑插件清单生成的描述符。
pub const DESCRIPTOR: &LogicalPluginDescriptor = &BUILTIN_PLUGINS[34];
/// 存储插件稳定的逻辑标识。
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
