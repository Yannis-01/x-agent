mod config_providers;
pub use config_providers::CONFIG_PROVIDERS;
mod config_update;
pub use config_update::CONFIG_UPDATE;
pub const CONTRACTS: &[&crate::SdkContract] = &[&CONFIG_PROVIDERS, &CONFIG_UPDATE];
