use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionCreateQuery;
use core_wire::requests::session::SessionCreateRequest;
use core_wire::responses::session::SessionCreateResponse200;

pub const SESSION_CREATE: Contract = Contract {
    id: "session.create",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<SessionCreateRequest>("SessionCreateRequest", true),
    responseType: "Session",
    method: "POST",
    path: "/session",
    tags: &["session"],
    summary: "创建会话",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<SessionCreateQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "已创建的会话",
        schema: Some(Schema::of::<SessionCreateResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "create",
    },
};
