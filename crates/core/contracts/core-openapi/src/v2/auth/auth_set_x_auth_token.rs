use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::auth::AuthSetXAuthTokenBody;
use core_wire::responses::auth::AuthSetXAuthTokenResponse200;

pub const AUTH_SET_X_AUTH_TOKEN: Contract = Contract {
    id: "auth.set_x_auth_token",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<AuthSetXAuthTokenBody>("SetXAuthTokenRequest", true),
    responseType: "SetXAuthTokenResult",
    method: "POST",
    path: "/auth/set-x-auth-token",
    tags: &["auth"],
    summary: "Set x-auth-token via SDK interface (non-interactive login)",
    description: Some(
        "Sets an x-auth-token directly via the SDK interface, equivalent to the CLI `codeagent --set-x-auth-token <token>` command. Validates the token, persists credentials (global or project-level), and returns the resulting account metadata. Use this for non-interactive login scenarios where the SDK client cannot drive an interactive OAuth/MFA flow.",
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
        description: "Token set successfully with accountId, env, expiresAt.",
        schema: Some(Schema::of::<AuthSetXAuthTokenResponse200>()),
    },
    capability: Capability {
        resource: "auth",
        action: "set_x_auth_token",
    },
};
