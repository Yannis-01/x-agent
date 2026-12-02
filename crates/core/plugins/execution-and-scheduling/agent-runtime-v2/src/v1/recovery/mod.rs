//! 启动恢复协调器。
//!
//! 恢复模型、计划转换和协调逻辑分别位于独立模块。

mod coordinator;
mod model;
mod plan;
pub use crate::v1::plugin::recovery as plugin;

pub use coordinator::*;
pub use model::*;
pub use plugin::{RecoveryEvidencePlugin, RecoveryEvidenceService};
pub use plugin::{RecoveryPlugin, RecoveryPluginError, RecoveryService, RecoveryServiceError};

#[cfg(test)]
#[path = "../../../tests/unit/v1/recovery/tests.rs"]
mod tests;
