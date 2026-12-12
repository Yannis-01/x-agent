use crate::{Auth, Response, SdkContract};
use core_wire::requests::workflow::WorkflowTemplatesQuery;
use core_wire::responses::workflow::WorkflowTemplatesResponse200;

/// `GET /workflow/templates` — 列出可用工作流模板。
pub const WORKFLOW_TEMPLATES: SdkContract = SdkContract::v2("workflow.templates")
    .get("/workflow/templates")
    .internal()
    .auth(Auth::scope("workflows:read"))
    .query::<WorkflowTemplatesQuery>()
    .tags(&["workflow"])
    .capability("workflow", "list")
    .summary("列出可用工作流模板")
    .returns(Response::json::<WorkflowTemplatesResponse200>(
        200,
        "WorkflowTemplatesResponse",
        "工作流模板列表",
    ));
