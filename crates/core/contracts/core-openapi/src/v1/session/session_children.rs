use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::session::SessionChildrenPath;
use core_wire::requests::session::SessionChildrenQuery;
use core_wire::responses::session::SessionChildrenResponse200;

pub const SESSION_CHILDREN: SdkContract = SdkContract::v1("session.children")
    .get("/session/{sessionID}/children")
    .public()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionChildrenPath>()
    .query::<SessionChildrenQuery>()
    .tags(&["session"])
    .summary("列出子会话")
    .returns(Response::json_schema(
        200,
        "SessionArray",
        "子会话",
        Schema::for_alias::<SessionChildrenResponse200, _>(
            core_wire::responses::session::SessionArraySchema,
        ),
    ));
