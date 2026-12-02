use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::prompt::SessionPreemptCancelBody;
use core_wire::requests::prompt::SessionPreemptCancelPath;
use core_wire::requests::prompt::SessionPreemptCancelQuery;
use core_wire::responses::prompt::SessionPreemptCancelResponse200;

pub const SESSION_PREEMPT_CANCEL: Contract = Contract {
    id: "session.preempt_cancel",
    visibility: "public",
    clientMethod: Some("preemptCancel"),
    requestType: RequestType::json::<SessionPreemptCancelBody>("PreemptCancelRequest", true),
    responseType: "PreemptCancelResponse",
    method: "POST",
    path: "/session/{sessionID}/preempt_cancel",
    tags: &["prompt"],
    summary: "撤销排队中的插队消息",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("prompt:write"),
    },
    paramsSchema: Some(Schema::of::<SessionPreemptCancelPath>()),
    querySchema: Some(Schema::of::<SessionPreemptCancelQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "逐条撤销结果",
        schema: Some(Schema::of::<SessionPreemptCancelResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "preempt_cancel",
    },
};
