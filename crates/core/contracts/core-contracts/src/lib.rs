#![allow(async_fn_in_trait)]

//! CodeAgent 共享的稳定契约。按标识、上下文、错误、事件、DTO 和 Trait 边界拆分模块。

pub mod application;
mod approval;
pub mod config;
mod context;
mod dto;
mod effect_ledger;
mod errors;
mod events;
pub mod fs;
mod ids;
pub mod memory;
pub mod model;
mod model_discovery;
pub mod model_selection;
mod notification_inbox;
pub mod plugin_management;
pub mod recovery;
pub mod runtime_health;
mod session_artifacts;
mod session_catalog;
mod session_commands;
mod session_data;
mod session_deletion;
mod session_export;
mod session_lifecycle;
mod session_projection;
pub mod settings;
mod snapshot_capture;
pub mod sse_event;
pub mod turn_runtime;
pub use model::*;
pub use model_discovery::*;
pub use model_selection::*;
pub use turn_runtime::*;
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
pub use sse_event::*;
pub use turn_admission::*;
pub use turn_context::*;
pub use turn_lifecycle::*;
pub use verified_events::*;
mod write_observation;
pub use write_observation::WriteTransactionOutcome;
pub mod artifact;
pub mod capability;
pub mod identity;
pub mod maintenance;
pub mod policy_advice;
pub mod updates;

pub use core_domain_events::{Durability, EventRecord};

pub mod runtime_diagnostics;

pub mod plugin_descriptor;
pub mod storage;

#[path = "execution-and-scheduling/mod.rs"]
pub mod execution_and_scheduling;
// 只导出子模块，不做类型 glob：`ids`/`runtime` 中的 `AgentId`、`ModelRef` 与 crate 根的
// `ids::AgentId`、`model::ModelRef` 同名但类型不同，经 `use crate::X` 引用时会产生歧义。
// 这些类型请通过 `core_contracts::execution_and_scheduling::X` 引用。
pub use execution_and_scheduling::delegates::*;
pub use execution_and_scheduling::{delegates, r#loop, r#loop::*, runtime};
mod subprocess;
mod tool_access;
mod tool_runtime;
pub use subprocess::*;
pub use tool_access::*;
pub use tool_runtime::*;
