use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionSideQuestionBody;
use core_wire::requests::session::SessionSideQuestionPath;
use core_wire::responses::session::SessionSideQuestionResponse200;

/// `POST /session/{sessionID}/side-question` — 切线提问——不切换上下文发送侧问题。
pub const SESSION_SIDE_QUESTION: Contract = Contract {
    id: "session.side_question",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<SessionSideQuestionBody>("SideQuestionRequest", true),
    responseType: "SideQuestionResponse",
    method: "POST",
    path: "/session/{sessionID}/side-question",
    tags: &["session"],
    summary: "切线提问——不切换上下文发送侧问题",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::derived::<SessionSideQuestionPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "侧问题响应结果",
        schema: Some(Schema::derived::<SessionSideQuestionResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "side_question",
    },
};
