use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionCdBody;
use core_wire::requests::session::SessionCdPath;
use core_wire::responses::session::SessionCdResponse200;

/// `POST /session/{sessionID}/cd` — 切换工作目录。
pub const SESSION_CD: Contract = Contract {
    id: "session.cd",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<SessionCdBody>("SessionCdRequest", true),
    responseType: "SessionCdResponse",
    method: "POST",
    path: "/session/{sessionID}/cd",
    tags: &["session"],
    summary: "切换工作目录",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::derived::<SessionCdPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "切换后的会话与目录信息",
        schema: Some(Schema::derived::<SessionCdResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "cd",
    },
};
