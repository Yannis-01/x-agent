#![allow(async_fn_in_trait)]

//! CodeAgent 共享的稳定契约。按标识、上下文、错误、事件、DTO 和 Trait 边界拆分模块。

mod approval;
mod context;
mod dto;
mod effect_ledger;
mod errors;
mod events;
mod ids;
mod notification_inbox;
mod session_artifacts;
mod session_catalog;
mod session_commands;
mod session_data;
mod session_deletion;
mod session_export;
mod session_lifecycle;
mod session_projection;
mod snapshot_capture;
mod traits;
mod turn_admission;
mod turn_context;
mod turn_lifecycle;
mod verified_events;

pub use approval::*;
pub use context::*;
pub use dto::*;
pub use effect_ledger::*;
pub use errors::*;
pub use events::*;
pub use ids::*;
pub use notification_inbox::*;
pub use session_artifacts::*;
pub use session_catalog::*;
pub use session_commands::*;
pub use session_data::*;
pub use session_deletion::*;
pub use session_export::*;
pub use session_lifecycle::*;
pub use session_projection::*;
pub use snapshot_capture::*;
pub use traits::*;
pub use turn_admission::*;
pub use turn_context::*;
pub use turn_lifecycle::*;
pub use verified_events::*;
