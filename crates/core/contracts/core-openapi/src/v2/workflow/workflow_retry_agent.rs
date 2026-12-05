use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::workflow::WorkflowRetryAgentPath;
use core_wire::responses::workflow::WorkflowRetryAgentResponse200;

/// `POST /workflow/{runId}/agents/{agentId}/retry` — 重试工作流中的指定 Agent。
pub const WORKFLOW_RETRY_AGENT: Contract = Contract {
    id: "workflow.retryAgent",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "WorkflowRetryAgentResponse",
    method: "POST",
    path: "/workflow/{runId}/agents/{agentId}/retry",
    tags: &["workflow"],
    summary: "重试工作流中的指定 Agent",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("workflows:write"),
    },
    paramsSchema: Some(Schema::derived::<WorkflowRetryAgentPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "重试结果",
        schema: Some(Schema::derived::<WorkflowRetryAgentResponse200>()),
    },
    capability: Capability {
        resource: "workflow",
        action: "write",
    },
};
