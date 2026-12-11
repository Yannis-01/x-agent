use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::auth::AuthSetXAuthTokenBody;
use core_wire::responses::auth::AuthSetXAuthTokenResponse200;

pub const AUTH_SET_X_AUTH_TOKEN: SdkContract = SdkContract::v2("auth.set_x_auth_token")
    .post("/auth/set-x-auth-token")
    .public()
    .auth(Auth::scope("auth:write"))
    .body(Body::required_json::<AuthSetXAuthTokenBody>("SetXAuthTokenRequest"))
    .tags(&["auth"])
    .summary("Set x-auth-token via SDK interface (non-interactive login)")
    .description("Sets an x-auth-token directly via the SDK interface, equivalent to the CLI `codeagent --set-x-auth-token <token>` command. Validates the token, persists credentials (global or project-level), and returns the resulting account metadata. Use this for non-interactive login scenarios where the SDK client cannot drive an interactive OAuth/MFA flow.")
    .returns(Response::json::<AuthSetXAuthTokenResponse200>(200, "SetXAuthTokenResult", "Token set successfully with accountId, env, expiresAt."));
