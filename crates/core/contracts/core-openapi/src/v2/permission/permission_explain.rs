use crate::{Auth, Response, SdkContract};
use core_wire::requests::permission::PermissionExplainPath;
use core_wire::responses::permission::PermissionExplainResponse200;

/// `GET /permission/{requestID}/explain` — Explain permission request risk via LLM.
pub const PERMISSION_EXPLAIN: SdkContract = SdkContract::v2("permission.explain")
    .get("/permission/{requestID}/explain")
    .internal()
    .auth(Auth::scope("permissions:read"))
    .path_params::<PermissionExplainPath>()
    .tags(&["permission"])
    .summary("Explain permission request risk via LLM")
    .returns(Response::json::<PermissionExplainResponse200>(
        200,
        "PermissionExplainResponse",
        "LLM explanation result with success/error",
    ));
