//! 受信任部署配置提供的开放模型接入。

mod config;
mod discovery;
mod plugin;

pub use config::{CustomModelConfig, ModelConnection, ProviderRegistration};
pub use plugin::{CustomModelPlugin, CustomModelPluginConfig, CustomModels};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::Factory;
