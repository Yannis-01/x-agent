//! YAML Profile, configuration publications, and feature flag evaluation.
#![doc = include_str!("../README.md")]

pub mod feature_flags;
pub mod hot_profile;
mod http;
mod manager;
mod plugin;
mod profile;
mod profile_changes;
mod profile_plugins;
mod publication;
pub mod settings;
pub use plugin::{ModelProviderSettings, SettingsPlugin, UserGlobalSettings};
pub use settings::StartupSettings;

pub use configuration_and_feature_flags_contracts::config::*;
pub use http::{HTTP_ROUTES, WorkspaceConfigResolver, WorkspaceConfigScopeError};
pub use manager::{ConfigManager, ConfigProposal, resolve_platform_login_policy};
pub use plugin::{FeatureFlagsPlugin, ProfilePlugin, ProfileService};
pub use profile::{PlatformLoginProfileExt, ProfileExt};
pub use publication::{PublishedProfile, PublishedRateLimits, RateLimitActivation};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
