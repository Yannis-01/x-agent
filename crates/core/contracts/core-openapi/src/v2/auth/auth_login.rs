use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::auth::AuthLoginBody;
use core_wire::responses::auth::AuthLoginResponse200;

pub const AUTH_LOGIN: Contract = Contract {
    id: "auth.login",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<AuthLoginBody>("LoginRequest", true),
    responseType: "LoginResult",
    method: "POST",
    path: "/auth/login",
    tags: &["auth"],
    summary: "Execute account login",
    description: Some("Executes an account login flow for the specified provider (devuc/idaas)."),
    auth: Auth {
        kind: "scope",
        scope: Some("auth:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Login result with provider, accountId, and authVersion.",
        schema: Some(Schema::of::<AuthLoginResponse200>()),
    },
    capability: Capability {
        resource: "auth",
        action: "login",
    },
};
