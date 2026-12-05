use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionRecapBody;
use core_wire::requests::session::SessionRecapPath;
use core_wire::requests::session::SessionRecapQuery;
use core_wire::responses::session::SessionRecapResponse200;

/// `POST /session/{sessionID}/recap` — Generate session recap.
pub const SESSION_RECAP: Contract = Contract {
    id: "session.recap",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<SessionRecapBody>("SessionRecapRequest", true),
    responseType: "RecapResponse",
    method: "POST",
    path: "/session/{sessionID}/recap",
    tags: &["session"],
    summary: "Generate session recap",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::derived::<SessionRecapPath>()),
    querySchema: Some(Schema::derived::<SessionRecapQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Recap result (model/language/duration/tokenUsage go via SSE)",
        schema: Some(Schema::derived::<SessionRecapResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "recap",
    },
};
