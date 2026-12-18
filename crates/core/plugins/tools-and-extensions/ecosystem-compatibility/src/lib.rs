//! CodeAgent 扩展脚本与 Core 事件之间的桥接插件。

mod descriptor;
mod env_access;
mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::extensions::{EXTENSION_PREFIX, enabled as plugin_extensions_enabled};
pub use plugin::{
    Activation, COMPONENT_ID, ExtensionSidecarConfig, ExtensionSidecarPlugin, Factory, LOG_TARGET,
};
