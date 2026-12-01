use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionContextPath;
use core_wire::requests::session::SessionContextQuery;
use core_wire::responses::session::SessionContextResponse200;

pub const SESSION_CONTEXT: Contract = Contract {
    id: "session.context",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "SessionContextResponse",
    method: "GET",
    path: "/session/{sessionID}/context",
    tags: &["session"],
    summary: "获取会话上下文用量",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::of::<SessionContextPath>()),
    querySchema: Some(Schema::of::<SessionContextQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "会话上下文用量，包含最大 token 数、已用 token 数和使用百分比",
        schema: Some(Schema::of::<SessionContextResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "context",
    },
};
