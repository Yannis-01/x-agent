mod config_providers;
pub use config_providers::CONFIG_PROVIDERS;
mod config_update;
pub use config_update::CONFIG_UPDATE;
mod config_validation;
pub use config_validation::CONFIG_VALIDATION;
/// V2 契约目录收录的配置操作。
pub const CONTRACTS: &[&crate::SdkContract] =
    &[&CONFIG_PROVIDERS, &CONFIG_UPDATE, &CONFIG_VALIDATION];
