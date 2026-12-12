use crate::{Auth, Response, SdkContract};
use core_wire::requests::session::SessionMessagesPath;
use core_wire::requests::session::SessionMessagesQuery;
use core_wire::responses::session::SessionMessagesResponse200;

pub const SESSION_MESSAGES: SdkContract = SdkContract::v1("session.messages")
    .get("/session/{sessionID}/message")
    .public()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionMessagesPath>()
    .query::<SessionMessagesQuery>()
    .tags(&["session"])
    .summary("列出消息")
    .returns(Response::json::<SessionMessagesResponse200>(
        200,
        "MessageWithPartsArrayWithCursor",
        "会话消息（含分页游标）",
    ));
