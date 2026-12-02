use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionUpdateBody;
use core_wire::requests::session::SessionUpdatePath;
use core_wire::requests::session::SessionUpdateQuery;
use core_wire::responses::session::SessionUpdateResponse200;

pub const SESSION_UPDATE: Contract = Contract {
    id: "session.update",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<SessionUpdateBody>("SessionUpdateRequest", true),
    responseType: "Session",
    method: "PATCH",
    path: "/session/{sessionID}",
    tags: &["session"],
    summary: "更新会话",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::of::<SessionUpdatePath>()),
    querySchema: Some(Schema::of::<SessionUpdateQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "已更新的会话",
        schema: Some(Schema::of::<SessionUpdateResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "update",
    },
};
