//! Public transport DTOs shared by the server and clients.
//! OpenAPI DTOs live under `requests`, `responses` and `events`, grouped by domain.
//! Types shared by both inputs have one name. Conflicting shapes use `V1` and
//! `V2` suffixes. Regenerate them with
//! `python3 scripts/generate_openapi_wire.py <openapi-v1.json> <openapi-v2.json>`.
//! Existing service DTOs are also available at the crate root.

pub mod events;
mod openapi_support;
pub mod requests;
pub mod responses;

pub use events::event::{EventDurability, EventEnvelope, EventPage, EventView};
pub use openapi_support::LiteralBool;
pub use requests::event::EventQuery;
pub use requests::permission::{ApprovalRespondRequest, CapabilityHttpRequest};
pub use requests::session::CreateSessionRequest;
pub use requests::turn::{CancelTurnRequest, ResumeTurnRequest, SubmitTurnRequest};
pub use responses::common::ErrorResponse;
pub use responses::event::EventBatchResponse;
pub use responses::global::{CapabilitiesResponse, HealthResponse};
pub use responses::permission::PolicyDecisionResponse;
pub use responses::recovery::{BackupRecoveryReadiness, BackupRecoveryTiming, RecoveryResponse};
pub use responses::session::SessionResponse;
pub use responses::turn::TurnResponse;
