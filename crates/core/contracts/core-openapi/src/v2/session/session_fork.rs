use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionForkBody;
use core_wire::requests::session::SessionForkPath;
use core_wire::requests::session::SessionForkQuery;
use core_wire::responses::session::SessionForkResponse200;

pub const SESSION_FORK: Contract = Contract {
    id: "session.fork",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<SessionForkBody>("SessionForkRequest", true),
    responseType: "Session",
    method: "POST",
    path: "/session/{sessionID}/fork",
    tags: &["session"],
    summary: "分叉会话",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::of::<SessionForkPath>()),
    querySchema: Some(Schema::of::<SessionForkQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "已分叉的会话",
        schema: Some(Schema::of::<SessionForkResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "fork",
    },
};
