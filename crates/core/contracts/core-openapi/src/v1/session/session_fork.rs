use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::SessionForkBody;
use core_wire::requests::session::SessionForkPath;
use core_wire::requests::session::SessionForkQuery;
use core_wire::responses::session::SessionForkResponse200;

pub const SESSION_FORK: SdkContract = SdkContract::v1("session.fork")
    .post("/session/{sessionID}/fork")
    .public()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionForkPath>()
    .query::<SessionForkQuery>()
    .body(Body::required_json::<SessionForkBody>("SessionForkRequest"))
    .tags(&["session"])
    .summary("分叉会话")
    .returns(Response::json::<SessionForkResponse200>(
        200,
        "Session",
        "已分叉的会话",
    ));
