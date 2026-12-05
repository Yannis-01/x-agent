use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::workflow::WorkflowAbortPath;
use core_wire::responses::workflow::WorkflowAbortResponse200;

/// `POST /workflow/{runId}/abort` — 终止运行中的工作流。
pub const WORKFLOW_ABORT: Contract = Contract {
    id: "workflow.abort",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "WorkflowAbortResponse",
    method: "POST",
    path: "/workflow/{runId}/abort",
    tags: &["workflow"],
    summary: "终止运行中的工作流",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("workflows:write"),
    },
    paramsSchema: Some(Schema::derived::<WorkflowAbortPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "终止结果",
        schema: Some(Schema::derived::<WorkflowAbortResponse200>()),
    },
    capability: Capability {
        resource: "workflow",
        action: "write",
    },
};
