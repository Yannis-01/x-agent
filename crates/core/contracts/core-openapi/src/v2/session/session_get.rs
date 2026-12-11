use crate::{Auth, Response, SdkContract};
use core_wire::requests::session::SessionGetPath;
use core_wire::requests::session::SessionGetQuery;
use core_wire::responses::session::SessionGetResponse200;

pub const SESSION_GET: SdkContract = SdkContract::v2("session.get")
    .get("/session/{sessionID}")
    .public()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionGetPath>()
    .query::<SessionGetQuery>()
    .tags(&["session"])
    .summary("获取会话")
    .returns(Response::json::<SessionGetResponse200>(
        200,
        "Session",
        "会话详情",
    ));
