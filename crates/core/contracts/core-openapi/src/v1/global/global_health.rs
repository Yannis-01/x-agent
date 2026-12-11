use crate::{Auth, Response, SdkContract};
use core_wire::responses::global::GlobalHealthResponse200;

pub const GLOBAL_HEALTH: SdkContract = SdkContract::v1("global.health")
    .get("/global/health")
    .public()
    .auth(Auth::scope("server:read"))
    .tags(&["global"])
    .summary("Get global health")
    .description("Adapts CodeAgent server health into the opencode global health projection.")
    .returns(Response::json::<GlobalHealthResponse200>(
        200,
        "GlobalHealthResponse",
        "Global health projection",
    ));
