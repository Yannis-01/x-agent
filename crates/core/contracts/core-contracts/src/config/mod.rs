//! 配置 Schema、快照和规范化验证。发布、历史管理与运行任务由配置插件负责。
pub mod changes;
mod error;
mod file_system;
pub mod plugins;
mod profile;
mod publication;
pub use publication::{PublishedRateLimits, RateLimitActivation};
mod validation;
pub use changes::{FieldChange, UpdatePolicy};
pub use error::ConfigError;
pub use file_system::{
    CorePrimitives, FileAccessProfile, FileSystemBackend, FileSystemProfile, FsObservationProfile,
};
pub use plugins::{
    PluginCatalog, PluginField, PluginProfile, PluginSchema, PluginSelectionPolicy,
    SecretReference, SettingKind, SettingValue,
};
pub use profile::{
    Backup, PluginHealth, Profile, RateLimit, Runtime, Security, Session, Storage, Transport,
};
use std::{sync::Arc, time::SystemTime};
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigSource {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug)]
pub struct ConfigSnapshot {
    pub revision: u64,
    pub schema_version: u32,
    pub created_at: SystemTime,
    pub profile: Profile,
    pub sources: Vec<ConfigSource>,
}

#[derive(Debug)]
pub struct ConfigChange {
    pub snapshot: Arc<ConfigSnapshot>,
    pub fields: Vec<FieldChange>,
}
