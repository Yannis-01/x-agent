use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::auth::AuthLogoutResponse200;

/// `POST /auth/logout` — Logout and clear auth data.
pub const AUTH_LOGOUT: Contract = Contract {
    id: "auth.logout",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "LogoutResult",
    method: "POST",
    path: "/auth/logout",
    tags: &["auth"],
    summary: "Logout and clear auth data",
    description: Some(
        "Disconnects the CodeAgent session by clearing all authentication data. Idempotent.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("auth:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Logout result with provider (null if no-op).",
        schema: Some(Schema::derived::<AuthLogoutResponse200>()),
    },
    capability: Capability {
        resource: "auth",
        action: "logout",
    },
};
