use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionUltraplanBody;
use core_wire::requests::session::SessionUltraplanPath;
use core_wire::requests::session::SessionUltraplanQuery;
use core_wire::responses::session::SessionUltraplanResponse200;

/// `POST /session/{sessionID}/ultraplan` — Run ultraplan for the session.
pub const SESSION_ULTRAPLAN: Contract = Contract {
    id: "session.ultraplan",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<SessionUltraplanBody>("UltraplanRequest", true),
    responseType: "UltraplanResponse",
    method: "POST",
    path: "/session/{sessionID}/ultraplan",
    tags: &["session"],
    summary: "Run ultraplan for the session",
    description: Some(
        "Triggers an ultraplan planning session. Returns ok/error with optional message.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::derived::<SessionUltraplanPath>()),
    querySchema: Some(Schema::derived::<SessionUltraplanQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Ultraplan result",
        schema: Some(Schema::derived::<SessionUltraplanResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "ultraplan",
    },
};
