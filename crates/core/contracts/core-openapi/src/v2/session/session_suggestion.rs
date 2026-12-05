use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionSuggestionPath;
use core_wire::responses::session::SessionSuggestionResponse200;

/// `POST /session/{sessionID}/suggestion` — 基于会话上下文生成下一条输入建议。
pub const SESSION_SUGGESTION: Contract = Contract {
    id: "session.suggestion",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "SuggestionResponse",
    method: "POST",
    path: "/session/{sessionID}/suggestion",
    tags: &["session"],
    summary: "基于会话上下文生成下一条输入建议",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::derived::<SessionSuggestionPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "建议生成结果",
        schema: Some(Schema::derived::<SessionSuggestionResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "suggestion",
    },
};
