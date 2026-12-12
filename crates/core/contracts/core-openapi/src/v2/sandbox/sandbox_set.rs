use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::sandbox::SandboxSetBody;
use core_wire::responses::sandbox::SandboxSetResponse200;

/// `POST /sandbox/set` — Update sandbox basic config.
pub const SANDBOX_SET: SdkContract = SdkContract::v2("sandbox.set")
    .post("/sandbox/set")
    .internal()
    .auth(Auth::scope("sandbox:write"))
    .body(Body::required_json::<SandboxSetBody>("SandboxSetRequest"))
    .tags(&["sandbox"])
    .capability("sandbox", "write")
    .summary("Update sandbox basic config")
    .returns(Response::json::<SandboxSetResponse200>(
        200,
        "SandboxSetResponse",
        "Update result",
    ));
