use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionHistoryQuery;
use core_wire::responses::session::SessionHistoryResponse200;

/// `GET /session/history` — Get input history (timestamped prompts) for a project directory.
pub const SESSION_HISTORY: Contract = Contract {
    id: "session.history",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "SessionHistoryResponse",
    method: "GET",
    path: "/session/history",
    tags: &["session"],
    summary: "Get input history (timestamped prompts) for a project directory",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<SessionHistoryQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "History entries (newest first, current session prioritized)",
        schema: Some(Schema::derived::<SessionHistoryResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "history",
    },
};
