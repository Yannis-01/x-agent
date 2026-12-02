use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionGetPath;
use core_wire::requests::session::SessionGetQuery;
use core_wire::responses::session::SessionGetResponse200;

pub const SESSION_GET: Contract = Contract {
    id: "session.get",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "Session",
    method: "GET",
    path: "/session/{sessionID}",
    tags: &["session"],
    summary: "获取会话",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::of::<SessionGetPath>()),
    querySchema: Some(Schema::of::<SessionGetQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "会话详情",
        schema: Some(Schema::of::<SessionGetResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "get",
    },
};
