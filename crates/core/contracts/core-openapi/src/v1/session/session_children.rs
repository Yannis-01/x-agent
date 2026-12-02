use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionChildrenPath;
use core_wire::requests::session::SessionChildrenQuery;
use core_wire::responses::session::SessionChildrenResponse200;

pub const SESSION_CHILDREN: Contract = Contract {
    id: "session.children",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "SessionArray",
    method: "GET",
    path: "/session/{sessionID}/children",
    tags: &["session"],
    summary: "列出子会话",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::of::<SessionChildrenPath>()),
    querySchema: Some(Schema::of::<SessionChildrenQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "子会话",
        schema: Some(Schema::for_alias::<SessionChildrenResponse200, _>(
            core_wire::responses::session::SessionArraySchema,
        )),
    },
    capability: Capability {
        resource: "session",
        action: "children",
    },
};
