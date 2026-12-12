use crate::{Auth, Response, SdkContract};
use core_wire::responses::auth::AuthLogoutResponse200;

/// `POST /auth/logout` — Logout and clear auth data.
pub const AUTH_LOGOUT: SdkContract = SdkContract::v2("auth.logout")
    .post("/auth/logout")
    .internal()
    .auth(Auth::scope("auth:write"))
    .tags(&["auth"])
    .summary("Logout and clear auth data")
    .description(
        "Disconnects the CodeAgent session by clearing all authentication data. Idempotent.",
    )
    .returns(Response::json::<AuthLogoutResponse200>(
        200,
        "LogoutResult",
        "Logout result with provider (null if no-op).",
    ));
