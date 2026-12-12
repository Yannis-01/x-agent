use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::SessionSideQuestionBody;
use core_wire::requests::session::SessionSideQuestionPath;
use core_wire::responses::session::SessionSideQuestionResponse200;

/// `POST /session/{sessionID}/side-question` — 切线提问——不切换上下文发送侧问题。
pub const SESSION_SIDE_QUESTION: SdkContract = SdkContract::v2("session.side_question")
    .post("/session/{sessionID}/side-question")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionSideQuestionPath>()
    .body(Body::required_json::<SessionSideQuestionBody>(
        "SideQuestionRequest",
    ))
    .tags(&["session"])
    .summary("切线提问——不切换上下文发送侧问题")
    .returns(Response::json::<SessionSideQuestionResponse200>(
        200,
        "SideQuestionResponse",
        "侧问题响应结果",
    ));
