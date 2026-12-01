use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionCommandBody;
use core_wire::requests::session::SessionCommandPath;
use core_wire::requests::session::SessionCommandQuery;
use core_wire::responses::session::SessionCommandResponse200;

pub const SESSION_COMMAND: Contract = Contract {
    id: "session.command",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<SessionCommandBody>("SessionCommandRequest", true),
    responseType: "SessionCommandResponse",
    method: "POST",
    path: "/session/{sessionID}/command",
    tags: &["session"],
    summary: "执行会话命令",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::of::<SessionCommandPath>()),
    querySchema: Some(Schema::of::<SessionCommandQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "带 parts 的助手消息类型",
        schema: Some(Schema::of::<SessionCommandResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "command",
    },
};
