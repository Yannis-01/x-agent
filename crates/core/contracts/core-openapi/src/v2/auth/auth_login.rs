use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::auth::AuthLoginBody;
use core_wire::responses::auth::AuthLoginResponse200;

pub const AUTH_LOGIN: SdkContract = SdkContract::v2("auth.login")
    .post("/auth/login")
    .public()
    .auth(Auth::scope("auth:write"))
    .body(Body::required_json::<AuthLoginBody>("LoginRequest"))
    .tags(&["auth"])
    .summary("Execute account login")
    .description("Executes an account login flow for the specified provider (devuc/idaas).")
    .returns(Response::json::<AuthLoginResponse200>(
        200,
        "LoginResult",
        "Login result with provider, accountId, and authVersion.",
    ));
