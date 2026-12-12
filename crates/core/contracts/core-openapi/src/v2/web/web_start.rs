use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::web::WebStartBody;
use core_wire::responses::web::WebStartResponse200;

/// `POST /web/start` — Start web service.
pub const WEB_START: SdkContract = SdkContract::v2("web.start")
    .post("/web/start")
    .internal()
    .auth(Auth::scope("web:write"))
    .body(Body::required_json::<WebStartBody>("WebStartRequest"))
    .tags(&["web"])
    .summary("Start web service")
    .description("Starts the local web service. Returns the host, port, and readiness state.")
    .returns(Response::json::<WebStartResponse200>(
        200,
        "WebStartResponse",
        "web service start result",
    ));
