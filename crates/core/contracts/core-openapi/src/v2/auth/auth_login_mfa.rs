use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::auth::AuthLoginMfaBody;
use core_wire::responses::auth::AuthLoginMfaResponse200;

pub const AUTH_LOGIN_MFA: SdkContract = SdkContract::v2("auth.login.mfa")
    .post("/auth/login/mfa")
    .public()
    .auth(Auth::scope("auth:write"))
    .body(Body::required_json::<AuthLoginMfaBody>("MfaLoginRequest"))
    .tags(&["auth"])
    .summary("Submit MFA verification code")
    .description("Submits an MFA verification code to complete an IDaaS login that was interrupted by mfa_required.")
    .returns(Response::json::<AuthLoginMfaResponse200>(200, "LoginResult", "Login result identical to a successful POST /auth/login."));
