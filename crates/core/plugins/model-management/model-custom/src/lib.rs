//! 受信任部署配置提供的开放模型接入。

mod catalog_refresh;
mod account_events;
mod catalog_storage;
mod config;
mod discovery;
mod http;
mod management;
mod plugin;
mod probe;
mod project_snapshot;
pub mod provider_api;
pub mod provider_store;
mod retry;
mod selection_settings;
mod settings;
pub use selection_settings::sync_selection;
mod snapshot;

pub use catalog_refresh::model_settings_document;
pub use catalog_storage::CatalogDatabase;
pub use config::{CustomModelConfig, ModelConnection, ProviderRegistration};
pub use discovery::{ActiveModelDiscovery, RefreshMode};
pub use http::{
    HTTP_ROUTES, HttpConfig, LockSettings, LockedSettingsFuture, ModelWorkspaceError,
    ModelWorkspaceHost, ProjectSettings, is_provider_read, is_provider_write,
};
pub use management::{
    LockedProviderSettings, ProviderManagement, ProviderManagementError, ProviderManagementPolicy,
};
pub use plugin::{
    CustomModelPlugin, CustomModelPluginConfig, CustomModels, read_catalog, read_selection_catalog,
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
