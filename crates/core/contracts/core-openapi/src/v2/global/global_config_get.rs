use crate::{Auth, Response, SdkContract};
use core_wire::responses::global::GlobalConfigGetResponse200;

pub const GLOBAL_CONFIG_GET: SdkContract = SdkContract::v2("global.config.get")
    .get("/global/config")
    .public()
    .auth(Auth::scope("config:read"))
    .tags(&["global"])
    .summary("Get global config adapter")
    .description("Returns global config info.")
    .returns(Response::json::<GlobalConfigGetResponse200>(
        200,
        "ConfigInfo",
        "Global config adapter response",
    ));
