//! YAML Profile 和运行时配置快照。
#![doc = include_str!("../README.md")]

mod manager;
mod plugin;
mod publication;
pub mod settings;
pub use plugin::SettingsPlugin;

pub use configuration_and_feature_flags_contracts::config::*;
pub use manager::{ConfigManager, ConfigProposal};
pub use plugin::{ProfilePlugin, ProfileService};
pub use publication::{PublishedProfile, PublishedRateLimits, RateLimitActivation};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
