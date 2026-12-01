use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::auth::AuthValidateBody;
use core_wire::responses::auth::AuthValidateResponse200;

pub const AUTH_VALIDATE: Contract = Contract {
    id: "auth.validate",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<AuthValidateBody>("ValidateRequest", true),
    responseType: "ValidateResponse",
    method: "POST",
    path: "/auth/validate",
    tags: &["auth"],
    summary: "Validate SDK client application ID and API key",
    description: Some(
        "Validates SDK client initialization credentials (appId and apiKey). Cloud switch controls whether validation is enabled. Always returns 200 with ValidateResponse body; use the success field to distinguish: success=true if credentials valid or fail-open (blocked=false or auth service unavailable); success=false if credentials invalid and blocked=true (SDK client creation will throw).",
    ),
    auth: Auth {
        kind: "public",
        scope: None,
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Validation result",
        schema: Some(Schema::of::<AuthValidateResponse200>()),
    },
    capability: Capability {
        resource: "auth",
        action: "validate",
    },
};
