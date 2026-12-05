use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::workflow::WorkflowListQuery;
use core_wire::responses::workflow::WorkflowListResponse200;

/// `GET /workflow/list` — 列出工作流运行历史。
pub const WORKFLOW_LIST: Contract = Contract {
    id: "workflow.list",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "WorkflowRunsListResponse",
    method: "GET",
    path: "/workflow/list",
    tags: &["workflow"],
    summary: "列出工作流运行历史",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("workflows:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<WorkflowListQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "工作流运行历史列表",
        schema: Some(Schema::derived::<WorkflowListResponse200>()),
    },
    capability: Capability {
        resource: "workflow",
        action: "list",
    },
};
