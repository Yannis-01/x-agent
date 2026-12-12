use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::SessionCommandBody;
use core_wire::requests::session::SessionCommandPath;
use core_wire::requests::session::SessionCommandQuery;
use core_wire::responses::session::SessionCommandResponse200;

pub const SESSION_COMMAND: SdkContract = SdkContract::v2("session.command")
    .post("/session/{sessionID}/command")
    .public()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionCommandPath>()
    .query::<SessionCommandQuery>()
    .body(Body::required_json::<SessionCommandBody>(
        "SessionCommandRequest",
    ))
    .tags(&["session"])
    .summary("执行会话命令")
    .returns(Response::json::<SessionCommandResponse200>(
        200,
        "SessionCommandResponse",
        "带 parts 的助手消息类型",
    ));
