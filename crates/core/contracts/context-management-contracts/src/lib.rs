//! Core-local context/session contracts and pending dependency types.

pub mod context;
pub mod event_envelope;
pub mod memory;
pub mod session;
pub mod session_management;

/// 视图投影副本记录原消息 uuid 的元数据键。
///
/// 投影把持久化消息换成 `is_persist=false` 的副本后，原文仍留在转录里；副本用这个键指回原文，
/// 使删除/回退等正式编辑的锚点仍能定位到原条目（不写操作条目、不改写转录）。
pub const ORIGINAL_UUID_META: &str = "originalUuid";
pub mod transcript;
pub mod validation;

pub use session::session_slug;
pub use validation::{parse_permission_mode, permission_mode_name, validate_session_id};

pub use context_management_external_contracts::BoxFuture;
pub use context_management_external_contracts::DecisionAction;
pub use context_management_external_contracts::context::QuerySource;
pub use context_management_external_contracts::session::service::SessionStartEvent;
pub use context_management_external_contracts::session::{SessionStartPayload, SessionStartSource};
pub use context_management_external_contracts::*;
pub use core_contracts::{
    CancellationToken, CheckpointId, SessionId, ToolCallId, TurnId, WorkspaceId,
};
pub use core_domain_events::{EventEnvelope, EventVisibility};
pub use event_envelope::{
    SessionEventEnvelope, build_session_facts_tags, message_facts_tags, session_facts_tags,
};
pub use model_access_contracts::inference::ToolSchema;
pub use tool_execution_contracts::{ToolCatalogApi, ToolCatalogError, ToolCatalogService};

pub use session_management::BoxFuture as SessionManagementBoxFuture;
