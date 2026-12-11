use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::SessionStatuslineBody;
use core_wire::requests::session::SessionStatuslinePath;
use core_wire::requests::session::SessionStatuslineQuery;
use core_wire::responses::session::SessionStatuslineResponse200;

/// `POST /session/{sessionID}/statusline` — 执行 statusLine 命令并返回 stdout。
pub const SESSION_STATUSLINE: SdkContract = SdkContract::v2("session.statusline")
    .post("/session/{sessionID}/statusline")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionStatuslinePath>()
    .query::<SessionStatuslineQuery>()
    .body(Body::required_json::<SessionStatuslineBody>(
        "StatusLineRequest",
    ))
    .tags(&["session"])
    .summary("执行 statusLine 命令并返回 stdout")
    .returns(Response::json::<SessionStatuslineResponse200>(
        200,
        "StatusLineResponse",
        "StatusLine 执行结果",
    ));
