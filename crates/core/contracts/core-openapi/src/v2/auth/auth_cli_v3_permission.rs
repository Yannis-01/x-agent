use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::auth::AuthCliV3PermissionResponse200;

/// `GET /auth/cli-v3-permission` — Query CLI v3 usage permission.
pub const AUTH_CLI_V3_PERMISSION: Contract = Contract {
    id: "auth.cli_v3_permission",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "CliV3PermissionResult",
    method: "GET",
    path: "/auth/cli-v3-permission",
    tags: &["auth"],
    summary: "Query CLI v3 usage permission",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("auth:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Permission check result (has_permission/success/reason).",
        schema: Some(Schema::derived::<AuthCliV3PermissionResponse200>()),
    },
    capability: Capability {
        resource: "auth",
        action: "cli_v3_permission",
    },
};
