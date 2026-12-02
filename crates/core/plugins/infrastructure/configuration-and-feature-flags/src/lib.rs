//! YAML Profile, configuration publications, and feature flag evaluation.
#![doc = include_str!("../README.md")]

pub mod feature_flags;
mod manager;
mod plugin;
mod publication;
pub mod settings;
pub use plugin::SettingsPlugin;

pub use core_contracts::config::*;
pub use manager::{ConfigManager, ConfigProposal};
pub use plugin::{FeatureFlagsPlugin, ProfilePlugin, ProfileService};
pub use publication::{PublishedProfile, PublishedRateLimits, RateLimitActivation};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
