//! Capability Gateway 和审批门禁。
//!
//! 模型和决策实现拆分到独立模块，根模块继续导出稳定公共 API。

mod models;
mod policy;

pub use models::*;
pub use policy::*;

pub use crate::plugin::gateway as plugin;
#[cfg(test)]
#[path = "../../tests/unit/gateway/tests.rs"]
mod tests;
pub use plugin::{PolicyPlugin, PolicyService, guard_gateway, validate_worker_call_identity};
