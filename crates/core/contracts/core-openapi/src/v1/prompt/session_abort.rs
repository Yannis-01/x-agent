use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::prompt::SessionAbortPath;
use core_wire::requests::prompt::SessionAbortQuery;
use core_wire::responses::prompt::SessionAbortResponse200;

pub const SESSION_ABORT: Contract = Contract {
    id: "session.abort",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "BooleanResponse",
    method: "POST",
    path: "/session/{sessionID}/abort",
    tags: &["prompt"],
    summary: "中止 prompt",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("prompt:write"),
    },
    paramsSchema: Some(Schema::of::<SessionAbortPath>()),
    querySchema: Some(Schema::of::<SessionAbortQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "中止结果",
        schema: Some(Schema::for_alias::<SessionAbortResponse200, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        )),
    },
    capability: Capability {
        resource: "session",
        action: "abort",
    },
};
