use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::global::GlobalConfigUpdateBody;
use core_wire::responses::global::GlobalConfigUpdateResponse200;

pub const GLOBAL_CONFIG_UPDATE: SdkContract = SdkContract::v2("global.config.update")
    .patch("/global/config")
    .public()
    .auth(Auth::scope("config:write"))
    .body(Body::required_json::<GlobalConfigUpdateBody>("ConfigPatch"))
    .tags(&["global"])
    .summary("Patch global config adapter")
    .description("Updates global config info and triggers lifecycle side effects when changed.")
    .returns(Response::json::<GlobalConfigUpdateResponse200>(
        200,
        "ConfigInfo",
        "Patched global config adapter response",
    ));
