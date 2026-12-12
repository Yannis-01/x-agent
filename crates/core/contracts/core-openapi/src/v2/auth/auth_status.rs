use crate::{Auth, Response, SdkContract};
use core_wire::responses::auth::AuthStatusResponse200;

pub const AUTH_STATUS: SdkContract = SdkContract::v2("auth.status")
    .get("/auth/status")
    .public()
    .auth(Auth::scope("auth:read"))
    .tags(&["auth"])
    .summary("Query current authentication status")
    .description("Returns the current authentication status of the process. Read-only, idempotent.")
    .returns(Response::json::<AuthStatusResponse200>(
        200,
        "AuthStatusResult",
        "Authentication status with provider, accountId, authVersion, expiresAt.",
    ));
