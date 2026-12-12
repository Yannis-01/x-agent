use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::obs::ObsStartBody;
use core_wire::responses::obs::ObsStartResponse200;

/// `POST /obs/start` — Start obs observability service.
pub const OBS_START: SdkContract = SdkContract::v2("obs.start")
    .post("/obs/start")
    .internal()
    .auth(Auth::scope("obs:write"))
    .body(Body::required_json::<ObsStartBody>("ObsStartRequest"))
    .tags(&["obs"])
    .summary("Start obs observability service")
    .description("Starts the local obs observability dashboard service. Returns the host, port, and readiness state.")
    .returns(Response::json::<ObsStartResponse200>(200, "ObsStartResponse", "obs service start result"));
