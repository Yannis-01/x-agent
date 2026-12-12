mod sandbox_get_config;
pub use sandbox_get_config::SANDBOX_GET_CONFIG;
mod sandbox_set;
pub use sandbox_set::SANDBOX_SET;
mod sandbox_setup;
pub use sandbox_setup::SANDBOX_SETUP;
/// V2 契约目录收录的沙箱配置与初始化操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[&SANDBOX_GET_CONFIG, &SANDBOX_SET, &SANDBOX_SETUP];
