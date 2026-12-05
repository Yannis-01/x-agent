mod sandbox_get_config;
pub use sandbox_get_config::SANDBOX_GET_CONFIG;
mod sandbox_set;
pub use sandbox_set::SANDBOX_SET;
mod sandbox_setup;
pub use sandbox_setup::SANDBOX_SETUP;
pub const CONTRACTS: &[&crate::Contract] = &[&SANDBOX_GET_CONFIG, &SANDBOX_SET, &SANDBOX_SETUP];
