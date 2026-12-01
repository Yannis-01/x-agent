use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::auth::AuthStatusResponse200;

pub const AUTH_STATUS: Contract = Contract {
    id: "auth.status",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "AuthStatusResult",
    method: "GET",
    path: "/auth/status",
    tags: &["auth"],
    summary: "Query current authentication status",
    description: Some(
        "Returns the current authentication status of the process. Read-only, idempotent.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("auth:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Authentication status with provider, accountId, authVersion, expiresAt.",
        schema: Some(Schema::of::<AuthStatusResponse200>()),
    },
    capability: Capability {
        resource: "auth",
        action: "status",
    },
};
