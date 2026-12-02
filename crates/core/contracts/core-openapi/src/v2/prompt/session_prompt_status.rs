use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::prompt::SessionPromptStatusPath;
use core_wire::requests::prompt::SessionPromptStatusQuery;
use core_wire::responses::prompt::SessionPromptStatusResponse200;

pub const SESSION_PROMPT_STATUS: Contract = Contract {
    id: "session.prompt_status",
    visibility: "public",
    clientMethod: Some("getPromptStatus"),
    requestType: RequestType::Void,
    responseType: "PromptStatusResponse",
    method: "GET",
    path: "/session/{sessionID}/prompt/{promptID}/status",
    tags: &["prompt"],
    summary: "查询单次 prompt 状态",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::of::<SessionPromptStatusPath>()),
    querySchema: Some(Schema::of::<SessionPromptStatusQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "prompt 运行状态",
        schema: Some(Schema::of::<SessionPromptStatusResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "prompt_status",
    },
};
