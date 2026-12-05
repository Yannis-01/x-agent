use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::permission::PermissionExplainPath;
use core_wire::responses::permission::PermissionExplainResponse200;

/// `GET /permission/{requestID}/explain` — Explain permission request risk via LLM.
pub const PERMISSION_EXPLAIN: Contract = Contract {
    id: "permission.explain",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "PermissionExplainResponse",
    method: "GET",
    path: "/permission/{requestID}/explain",
    tags: &["permission"],
    summary: "Explain permission request risk via LLM",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("permissions:read"),
    },
    paramsSchema: Some(Schema::derived::<PermissionExplainPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "LLM explanation result with success/error",
        schema: Some(Schema::derived::<PermissionExplainResponse200>()),
    },
    capability: Capability {
        resource: "permission",
        action: "explain",
    },
};
