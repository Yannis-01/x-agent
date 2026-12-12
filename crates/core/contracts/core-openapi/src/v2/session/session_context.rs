use crate::{Auth, Response, SdkContract};
use core_wire::requests::session::SessionContextPath;
use core_wire::requests::session::SessionContextQuery;
use core_wire::responses::session::SessionContextResponse200;

pub const SESSION_CONTEXT: SdkContract = SdkContract::v2("session.context")
    .get("/session/{sessionID}/context")
    .public()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionContextPath>()
    .query::<SessionContextQuery>()
    .tags(&["session"])
    .summary("获取会话上下文用量")
    .returns(Response::json::<SessionContextResponse200>(
        200,
        "SessionContextResponse",
        "会话上下文用量，包含最大 token 数、已用 token 数和使用百分比",
    ));
