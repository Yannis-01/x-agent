use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::session::SessionStatusResponse200;

pub const SESSION_STATUS: Contract = Contract {
    id: "session.status",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "SessionStatusMap",
    method: "GET",
    path: "/session/status",
    tags: &["session"],
    summary: "获取会话状态映射",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "会话状态映射",
        schema: Some(Schema::for_alias::<SessionStatusResponse200, _>(
            core_wire::responses::session::SessionStatusMapSchema,
        )),
    },
    capability: Capability {
        resource: "session",
        action: "status",
    },
};
