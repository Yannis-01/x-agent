use crate::{Auth, Response, SdkContract};
use core_wire::responses::auth::AuthCliV3PermissionResponse200;

/// `GET /auth/cli-v3-permission` — Query CLI v3 usage permission.
pub const AUTH_CLI_V3_PERMISSION: SdkContract = SdkContract::v2("auth.cli_v3_permission")
    .get("/auth/cli-v3-permission")
    .internal()
    .auth(Auth::scope("auth:read"))
    .tags(&["auth"])
    .summary("Query CLI v3 usage permission")
    .returns(Response::json::<AuthCliV3PermissionResponse200>(
        200,
        "CliV3PermissionResult",
        "Permission check result (has_permission/success/reason).",
    ));
