//! YAML Profile 和运行时配置快照。

mod changes;
mod error;
mod manager;
mod plugin;
mod plugins;
mod profile;
mod publication;
mod validation;

pub use changes::{FieldChange, UpdatePolicy};
pub use error::ConfigError;
pub use manager::{
    ConfigChange, ConfigManager, ConfigProposal, ConfigSnapshot, ConfigSource, SCHEMA_VERSION,
};
pub use plugin::{ProfilePlugin, ProfileService};
pub use plugins::{
    PluginCatalog, PluginField, PluginProfile, PluginSchema, PluginSelectionPolicy,
    SecretReference, SettingKind, SettingValue,
};
pub use profile::{
    Backup, PluginHealth, Profile, RateLimit, Runtime, Security, Session, Storage, Transport,
};
pub use publication::{PublishedProfile, PublishedRateLimits, RateLimitActivation};
