use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::session::SessionListQuery;
use core_wire::responses::session::SessionListResponse200;

pub const SESSION_LIST: SdkContract = SdkContract::v1("session.list")
    .get("/session")
    .public()
    .auth(Auth::scope("sessions:read"))
    .query::<SessionListQuery>()
    .tags(&["session"])
    .summary("列出会话")
    .returns(Response::json_schema(
        200,
        "SessionArray",
        "会话列表",
        Schema::for_alias::<SessionListResponse200, _>(
            core_wire::responses::session::SessionArraySchema,
        ),
    ));
