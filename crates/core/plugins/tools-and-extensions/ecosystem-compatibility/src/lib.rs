//! CodeAgent 扩展脚本与 Core 事件之间的桥接插件。

mod descriptor;
mod env_access;
mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::discovery::{self, DiscoverySources, NpmExtension};
pub use plugin::extensions::EXTENSION_PREFIX;
pub use plugin::{
    Activation, COMPONENT_ID, ExtensionSidecarConfig, ExtensionSidecarPlugin, Factory, LOG_TARGET,
    LegacyReloadSources, LegacySessionGrants,
};
