use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::SessionCdBody;
use core_wire::requests::session::SessionCdPath;
use core_wire::responses::session::SessionCdResponse200;

/// `POST /session/{sessionID}/cd` — 切换工作目录。
pub const SESSION_CD: SdkContract = SdkContract::v2("session.cd")
    .post("/session/{sessionID}/cd")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionCdPath>()
    .body(Body::required_json::<SessionCdBody>("SessionCdRequest"))
    .tags(&["session"])
    .summary("切换工作目录")
    .returns(Response::json::<SessionCdResponse200>(
        200,
        "SessionCdResponse",
        "切换后的会话与目录信息",
    ));
