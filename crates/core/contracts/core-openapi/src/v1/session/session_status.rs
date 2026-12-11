use crate::{Auth, Response, Schema, SdkContract};
use core_wire::responses::session::SessionStatusResponse200;

pub const SESSION_STATUS: SdkContract = SdkContract::v1("session.status")
    .get("/session/status")
    .public()
    .auth(Auth::scope("sessions:read"))
    .tags(&["session"])
    .summary("获取会话状态映射")
    .returns(Response::json_schema(
        200,
        "SessionStatusMap",
        "会话状态映射",
        Schema::for_alias::<SessionStatusResponse200, _>(
            core_wire::responses::session::SessionStatusMapSchema,
        ),
    ));
