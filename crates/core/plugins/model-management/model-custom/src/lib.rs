//! 受信任部署配置提供的开放模型接入。

mod catalog_storage;
mod config;
mod discovery;
mod management;
mod plugin;
mod probe;
mod project_snapshot;
pub mod provider_api;
pub mod provider_store;
mod retry;
mod settings;
mod snapshot;

pub use catalog_storage::CatalogDatabase;
pub use config::{CustomModelConfig, ModelConnection, ProviderRegistration};
pub use discovery::ActiveModelDiscovery;
pub use management::{
    LockedProviderSettings, ProviderManagement, ProviderManagementError, ProviderManagementPolicy,
};
pub use plugin::{
    CustomModelPlugin, CustomModelPluginConfig, CustomModels, read_catalog,
    with_catalog_publication,
};
pub use probe::{ProbeError, ProbeReply};
pub use project_snapshot::{ProjectModelSnapshots, SettingsModelConnections};
pub use settings::{
    CustomProviderSettings, CustomSettings, GatewayRequestOptions, LegacyProviderSettings,
    ModelProtocol,
};
pub use snapshot::{ProviderSnapshot, replace_provider_snapshots, retire_replaced_discoveries};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::Factory;

mod env_access;

/// Called only for accepted user-provider keys, never from a project credential.
pub fn has_environment_credential(name: &str) -> bool {
    env_access::ENVIRONMENT
        .credential(name)
        .ok()
        .flatten()
        .and_then(|v| v.into_string().ok())
        .map(zeroize::Zeroizing::new)
        .is_some_and(|v| !v.trim().is_empty())
}
