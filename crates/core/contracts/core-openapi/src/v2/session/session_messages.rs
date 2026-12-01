use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionMessagesPath;
use core_wire::requests::session::SessionMessagesQuery;
use core_wire::responses::session::SessionMessagesResponse200;

pub const SESSION_MESSAGES: Contract = Contract {
    id: "session.messages",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "MessageWithPartsArrayWithCursor",
    method: "GET",
    path: "/session/{sessionID}/message",
    tags: &["session"],
    summary: "列出消息",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::of::<SessionMessagesPath>()),
    querySchema: Some(Schema::of::<SessionMessagesQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "会话消息（含分页游标）",
        schema: Some(Schema::of::<SessionMessagesResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "messages",
    },
};
