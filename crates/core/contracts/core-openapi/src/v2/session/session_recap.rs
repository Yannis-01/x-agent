use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::SessionRecapBody;
use core_wire::requests::session::SessionRecapPath;
use core_wire::requests::session::SessionRecapQuery;
use core_wire::responses::session::SessionRecapResponse200;

/// `POST /session/{sessionID}/recap` — Generate session recap.
pub const SESSION_RECAP: SdkContract = SdkContract::v2("session.recap")
    .post("/session/{sessionID}/recap")
    .internal()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionRecapPath>()
    .query::<SessionRecapQuery>()
    .body(Body::required_json::<SessionRecapBody>(
        "SessionRecapRequest",
    ))
    .tags(&["session"])
    .summary("Generate session recap")
    .returns(Response::json::<SessionRecapResponse200>(
        200,
        "RecapResponse",
        "Recap result (model/language/duration/tokenUsage go via SSE)",
    ));
