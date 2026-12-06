//! compact-auto 的阈值触发、告警与熔断实现。

#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod compact_auto;
pub mod config;
pub(crate) mod state;

pub use compact_auto::CompactAuto;
pub use config::AutoCompactConfig;
pub use state::AutoCompactTrackingState;

pub use crate::plugin::codeagent::compact_auto::CompactAutoPlugin;
