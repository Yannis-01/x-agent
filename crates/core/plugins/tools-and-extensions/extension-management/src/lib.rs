//! 插件 Manifest、签名信任根、生命周期和路由管理。

mod certification;
mod compatibility;
mod dependencies;
mod http;
mod installation;
mod lifecycle;
mod local_install;
mod manifest;
mod package;
mod plugin;
mod routing;
mod runtime_health;
mod state_schema;
mod trust;
mod version_range;

pub use certification::*;
pub use compatibility::*;
pub use dependencies::*;
pub use http::HTTP_ROUTES;
pub use installation::*;
pub use lifecycle::*;
pub use local_install::*;
pub use manifest::*;
pub use package::*;
pub use plugin::{
    ManagedPluginError, PluginInventoryPlugin, PluginInventoryService, PluginInventorySource,
    PluginManagerPlugin, PluginManagerService,
};
pub use routing::*;
pub use runtime_health::*;
pub use state_schema::{StateSchemaError, VerifiedStateSchema};
pub use trust::*;

// 测试模块独立保存，避免把运行时代码与回归用例混在同一文件。
#[cfg(test)]
#[path = "../tests/unit/tests.rs"]
mod tests;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
