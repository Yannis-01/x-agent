use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionStatuslineBody;
use core_wire::requests::session::SessionStatuslinePath;
use core_wire::requests::session::SessionStatuslineQuery;
use core_wire::responses::session::SessionStatuslineResponse200;

/// `POST /session/{sessionID}/statusline` — 执行 statusLine 命令并返回 stdout。
pub const SESSION_STATUSLINE: Contract = Contract {
    id: "session.statusline",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<SessionStatuslineBody>("StatusLineRequest", true),
    responseType: "StatusLineResponse",
    method: "POST",
    path: "/session/{sessionID}/statusline",
    tags: &["session"],
    summary: "执行 statusLine 命令并返回 stdout",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::derived::<SessionStatuslinePath>()),
    querySchema: Some(Schema::derived::<SessionStatuslineQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "StatusLine 执行结果",
        schema: Some(Schema::derived::<SessionStatuslineResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "statusline",
    },
};
