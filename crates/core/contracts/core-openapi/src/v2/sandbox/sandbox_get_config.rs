use crate::{Auth, Response, SdkContract};
use core_wire::responses::sandbox::SandboxGetConfigResponse200;

/// `GET /sandbox/config` — Get sandbox config and status.
pub const SANDBOX_GET_CONFIG: SdkContract = SdkContract::v2("sandbox.getConfig")
    .get("/sandbox/config")
    .internal()
    .auth(Auth::scope("sandbox:read"))
    .tags(&["sandbox"])
    .capability("sandbox", "read")
    .summary("Get sandbox config and status")
    .returns(Response::json::<SandboxGetConfigResponse200>(
        200,
        "SandboxConfigResponse",
        "Sandbox config and status",
    ));
