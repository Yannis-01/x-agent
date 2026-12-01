use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::auth::AuthLoginMfaBody;
use core_wire::responses::auth::AuthLoginMfaResponse200;

pub const AUTH_LOGIN_MFA: Contract = Contract {
    id: "auth.login.mfa",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<AuthLoginMfaBody>("MfaLoginRequest", true),
    responseType: "LoginResult",
    method: "POST",
    path: "/auth/login/mfa",
    tags: &["auth"],
    summary: "Submit MFA verification code",
    description: Some(
        "Submits an MFA verification code to complete an IDaaS login that was interrupted by mfa_required.",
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
        description: "Login result identical to a successful POST /auth/login.",
        schema: Some(Schema::of::<AuthLoginMfaResponse200>()),
    },
    capability: Capability {
        resource: "auth",
        action: "login.mfa",
    },
};
