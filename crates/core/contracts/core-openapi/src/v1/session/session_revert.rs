use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::SessionRevertBody;
use core_wire::requests::session::SessionRevertPath;
use core_wire::requests::session::SessionRevertQuery;
use core_wire::responses::session::SessionRevertResponse200;

pub const SESSION_REVERT: SdkContract = SdkContract::v1("session.revert")
    .post("/session/{sessionID}/revert")
    .public()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionRevertPath>()
    .query::<SessionRevertQuery>()
    .body(Body::required_json::<SessionRevertBody>(
        "SessionRevertRequest",
    ))
    .tags(&["session"])
    .summary("回退会话")
    .returns(Response::json::<SessionRevertResponse200>(
        200,
        "Session",
        "已回退的会话",
    ));
