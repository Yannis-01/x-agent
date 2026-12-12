use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::sandbox::SandboxSetupBody;
use core_wire::responses::sandbox::SandboxSetupResponse200;

/// `POST /sandbox/setup` — Run Windows sandbox setup (elevated/unelevated).
pub const SANDBOX_SETUP: SdkContract = SdkContract::v2("sandbox.setup")
    .post("/sandbox/setup")
    .internal()
    .auth(Auth::scope("sandbox:write"))
    .body(Body::required_json::<SandboxSetupBody>(
        "SandboxSetupRequest",
    ))
    .tags(&["sandbox"])
    .summary("Run Windows sandbox setup (elevated/unelevated)")
    .returns(Response::json::<SandboxSetupResponse200>(
        200,
        "SandboxSetupResponse",
        "Setup result",
    ));
