use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::workflow::WorkflowRunBody;
use core_wire::requests::workflow::WorkflowRunPath;
use core_wire::responses::workflow::WorkflowRunResponse200;

/// `POST /workflow/{workflowName}/run` — 运行指定工作流。
pub const WORKFLOW_RUN: Contract = Contract {
    id: "workflow.run",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<WorkflowRunBody>("WorkflowRunBody", true),
    responseType: "WorkflowRunResponse",
    method: "POST",
    path: "/workflow/{workflowName}/run",
    tags: &["workflow"],
    summary: "运行指定工作流",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("workflows:write"),
    },
    paramsSchema: Some(Schema::derived::<WorkflowRunPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "工作流已提交执行",
        schema: Some(Schema::derived::<WorkflowRunResponse200>()),
    },
    capability: Capability {
        resource: "workflow",
        action: "run",
    },
};
