//! 应用协调层。按 Session 串行执行 Turn，并在内核外维护协议级幂等和
//! 乐观版本检查。

mod errors;
mod models;
pub use crate::v1::plugin::application as plugin;
mod recovery;
mod session;
mod state;

pub use errors::AppError;
pub use models::{SESSION_QUEUE_LIMIT, TurnSnapshot, TurnTransition};
pub use plugin::{AppAccessError, AppGuard, AppPlugin, AppService, guard_state};
pub use session::SessionCoordinator;
pub use state::AppState;

#[cfg(test)]
#[path = "../../../tests/unit/v1/application/tests.rs"]
mod tests;
