//! 受信任部署配置提供的开放模型接入。

mod catalog_storage;
mod config;
mod discovery;
mod plugin;
pub mod provider_store;
mod retry;
mod settings;
mod snapshot;

pub use catalog_storage::CatalogDatabase;
pub use config::{CustomModelConfig, ModelConnection, ProviderRegistration};
pub use discovery::ActiveModelDiscovery;
pub use plugin::{CustomModelPlugin, CustomModelPluginConfig, CustomModels};
pub use settings::{CustomProviderSettings, CustomSettings, LegacyProviderSettings, ModelProtocol};
pub use snapshot::{ProviderSnapshot, replace_provider_snapshots, retire_replaced_discoveries};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::Factory;
