use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionListQuery;
use core_wire::responses::session::SessionListResponse200;

pub const SESSION_LIST: Contract = Contract {
    id: "session.list",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "SessionArray",
    method: "GET",
    path: "/session",
    tags: &["session"],
    summary: "列出会话",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<SessionListQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "会话列表",
        schema: Some(Schema::for_alias::<SessionListResponse200, _>(
            core_wire::responses::session::SessionArraySchema,
        )),
    },
    capability: Capability {
        resource: "session",
        action: "list",
    },
};
