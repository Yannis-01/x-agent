use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::workflow::WorkflowTemplatesQuery;
use core_wire::responses::workflow::WorkflowTemplatesResponse200;

/// `GET /workflow/templates` — 列出可用工作流模板。
pub const WORKFLOW_TEMPLATES: Contract = Contract {
    id: "workflow.templates",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "WorkflowTemplatesResponse",
    method: "GET",
    path: "/workflow/templates",
    tags: &["workflow"],
    summary: "列出可用工作流模板",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("workflows:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<WorkflowTemplatesQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "工作流模板列表",
        schema: Some(Schema::derived::<WorkflowTemplatesResponse200>()),
    },
    capability: Capability {
        resource: "workflow",
        action: "list",
    },
};
