mod global_health;
pub use global_health::GLOBAL_HEALTH;
mod global_event;
pub use global_event::GLOBAL_EVENT;
mod global_config_get;
pub use global_config_get::GLOBAL_CONFIG_GET;
mod global_config_update;
pub use global_config_update::GLOBAL_CONFIG_UPDATE;
mod global_optimize_prompt;
pub use global_optimize_prompt::GLOBAL_OPTIMIZE_PROMPT;
mod global_telemetry_event;
pub use global_telemetry_event::GLOBAL_TELEMETRY_EVENT;
mod global_guide;
pub use global_guide::GLOBAL_GUIDE;
pub const CONTRACTS: &[&crate::SdkContract] = &[
    &GLOBAL_HEALTH,
    &GLOBAL_EVENT,
    &GLOBAL_CONFIG_GET,
    &GLOBAL_CONFIG_UPDATE,
    &GLOBAL_OPTIMIZE_PROMPT,
    &GLOBAL_TELEMETRY_EVENT,
    &GLOBAL_GUIDE,
];
