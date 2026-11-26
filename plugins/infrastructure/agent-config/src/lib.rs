//! YAML Profile 和运行时配置快照。

mod manager;
mod plugin;
mod publication;

pub use agent_contracts::config::*;
pub use manager::{ConfigManager, ConfigProposal};
pub use plugin::{ProfilePlugin, ProfileService};
pub use publication::{PublishedProfile, PublishedRateLimits, RateLimitActivation};
