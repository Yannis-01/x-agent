use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionRevertBody;
use core_wire::requests::session::SessionRevertPath;
use core_wire::requests::session::SessionRevertQuery;
use core_wire::responses::session::SessionRevertResponse200;

pub const SESSION_REVERT: Contract = Contract {
    id: "session.revert",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<SessionRevertBody>("SessionRevertRequest", true),
    responseType: "Session",
    method: "POST",
    path: "/session/{sessionID}/revert",
    tags: &["session"],
    summary: "回退会话",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::of::<SessionRevertPath>()),
    querySchema: Some(Schema::of::<SessionRevertQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "已回退的会话",
        schema: Some(Schema::of::<SessionRevertResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "revert",
    },
};
