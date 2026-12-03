//! 受信任部署配置提供的开放模型接入。

mod config;
mod discovery;
mod plugin;
pub mod provider_store;
mod retry;
mod settings;
mod snapshot;

pub use config::{CustomModelConfig, ModelConnection, ProviderRegistration};
pub use discovery::ActiveModelDiscovery;
pub use plugin::{CustomModelPlugin, CustomModelPluginConfig, CustomModels};
pub use settings::{CustomProviderSettings, CustomSettings, LegacyProviderSettings, ModelProtocol};
pub use snapshot::{ProviderSnapshot, replace_provider_snapshots};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::Factory;
