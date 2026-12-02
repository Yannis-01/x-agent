//! Public transport DTOs shared by the server and clients.
//! OpenAPI DTOs live under `requests`, `responses` and `events`, grouped by domain.
//! Their Rust fields and schema annotations define the exported HTTP payloads.
//! On optional non-null fields, `serde(default, skip_serializing_if = "Option::is_none")`
//! makes the key optional and `schemars(required)` describes its value when present.
//! Existing service DTOs are also available at the crate root.

pub mod events;
mod openapi_support;
pub mod profile;
pub mod requests;
pub mod responses;

pub use events::event::{EventDurability, EventEnvelope, EventPage, EventView};
pub use openapi_support::LiteralBool;
pub use requests::event::EventQuery;
pub use requests::permission::{ApprovalRespondRequest, CapabilityHttpRequest};
pub use requests::session::CreateSessionRequest;
pub use requests::turn::{
    CancelTurnRequest, PromptAsyncRequest, ResumeTurnRequest, SubmitTurnRequest,
};
pub use responses::common::ErrorResponse;
pub use responses::event::EventBatchResponse;
pub use responses::global::{CapabilitiesResponse, HealthResponse};
pub use responses::permission::PolicyDecisionResponse;
pub use responses::recovery::{BackupRecoveryReadiness, BackupRecoveryTiming, RecoveryResponse};
pub use responses::session::SessionResponse;
pub use responses::turn::{PromptAsyncReceipt, TurnResponse};
mod model;
pub use model::*;
pub mod updates;
