use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::workflow::WorkflowGetInstancePath;
use core_wire::requests::workflow::WorkflowGetInstanceQuery;
use core_wire::responses::workflow::WorkflowGetInstanceResponse200;

/// `GET /workflow/{runId}` — 获取工作流运行详情。
pub const WORKFLOW_GET_INSTANCE: Contract = Contract {
    id: "workflow.getInstance",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "WorkflowRunDetail",
    method: "GET",
    path: "/workflow/{runId}",
    tags: &["workflow"],
    summary: "获取工作流运行详情",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("workflows:read"),
    },
    paramsSchema: Some(Schema::derived::<WorkflowGetInstancePath>()),
    querySchema: Some(Schema::derived::<WorkflowGetInstanceQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "工作流运行详情（含阶段、日志、预算、进度等）",
        schema: Some(Schema::derived::<WorkflowGetInstanceResponse200>()),
    },
    capability: Capability {
        resource: "workflow",
        action: "read",
    },
};
