use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::web::WebStartBody;
use core_wire::responses::web::WebStartResponse200;

/// `POST /web/start` — Start web service.
pub const WEB_START: Contract = Contract {
    id: "web.start",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<WebStartBody>("WebStartRequest", true),
    responseType: "WebStartResponse",
    method: "POST",
    path: "/web/start",
    tags: &["web"],
    summary: "Start web service",
    description: Some("Starts the local web service. Returns the host, port, and readiness state."),
    auth: Auth {
        kind: "scope",
        scope: Some("web:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "web service start result",
        schema: Some(Schema::derived::<WebStartResponse200>()),
    },
    capability: Capability {
        resource: "web",
        action: "start",
    },
};
