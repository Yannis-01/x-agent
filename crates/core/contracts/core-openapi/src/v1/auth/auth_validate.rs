use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::auth::AuthValidateBody;
use core_wire::responses::auth::AuthValidateResponse200;

pub const AUTH_VALIDATE: SdkContract = SdkContract::v1("auth.validate")
    .post("/auth/validate")
    .public()
    .auth(Auth::public())
    .body(Body::required_json::<AuthValidateBody>("ValidateRequest"))
    .tags(&["auth"])
    .summary("Validate SDK client application ID and API key")
    .description("Validates SDK client initialization credentials (appId and apiKey). Cloud switch controls whether validation is enabled. Always returns 200 with ValidateResponse body; use the success field to distinguish: success=true if credentials valid or fail-open (blocked=false or auth service unavailable); success=false if credentials invalid and blocked=true (SDK client creation will throw).")
    .returns(Response::json::<AuthValidateResponse200>(200, "ValidateResponse", "Validation result"));
