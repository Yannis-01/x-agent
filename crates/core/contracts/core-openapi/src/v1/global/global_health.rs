use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::global::GlobalHealthResponse200;

pub const GLOBAL_HEALTH: Contract = Contract {
    id: "global.health",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "GlobalHealthResponse",
    method: "GET",
    path: "/global/health",
    tags: &["global"],
    summary: "Get global health",
    description: Some("Adapts CodeAgent server health into the opencode global health projection."),
    auth: Auth {
        kind: "scope",
        scope: Some("server:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Global health projection",
        schema: Some(Schema::of::<GlobalHealthResponse200>()),
    },
    capability: Capability {
        resource: "global",
        action: "health",
    },
};
