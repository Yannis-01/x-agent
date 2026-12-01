//! YAML Profile 和运行时配置快照。
#![doc = include_str!("../README.md")]

mod manager;
mod plugin;
mod publication;
pub mod settings;
pub use plugin::{SettingsPlugin, WorkspaceChanges, WorkspaceChangesPlugin};

pub use core_contracts::config::*;
pub use manager::{ConfigManager, ConfigProposal};
pub use plugin::{ProfilePlugin, ProfileService};
pub use publication::{PublishedProfile, PublishedRateLimits, RateLimitActivation};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
