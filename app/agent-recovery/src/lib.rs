//! 启动恢复协调器。
//!
//! 恢复模型、计划转换和协调逻辑分别位于独立模块。

mod apply;
mod coordinator;
mod evidence;
mod model;
mod plan;
mod plugin;

pub use coordinator::*;
pub use evidence::{RecoveryEvidencePlugin, RecoveryEvidenceService};
pub use model::*;
pub use plugin::{RecoveryPlugin, RecoveryPluginError, RecoveryService, RecoveryServiceError};

#[cfg(test)]
#[path = "../tests/unit/tests.rs"]
mod tests;
