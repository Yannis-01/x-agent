use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::workflow::WorkflowSkipAgentPath;
use core_wire::responses::workflow::WorkflowSkipAgentResponse200;

/// `POST /workflow/{runId}/agents/{agentId}/skip` — 跳过工作流中的指定 Agent。
pub const WORKFLOW_SKIP_AGENT: Contract = Contract {
    id: "workflow.skipAgent",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "WorkflowSkipAgentResponse",
    method: "POST",
    path: "/workflow/{runId}/agents/{agentId}/skip",
    tags: &["workflow"],
    summary: "跳过工作流中的指定 Agent",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("workflows:write"),
    },
    paramsSchema: Some(Schema::derived::<WorkflowSkipAgentPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "跳过结果",
        schema: Some(Schema::derived::<WorkflowSkipAgentResponse200>()),
    },
    capability: Capability {
        resource: "workflow",
        action: "write",
    },
};
