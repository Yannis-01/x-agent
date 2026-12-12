use crate::{Auth, Response, SdkContract};
use core_wire::requests::workflow::WorkflowListQuery;
use core_wire::responses::workflow::WorkflowListResponse200;

/// `GET /workflow/list` — 列出工作流运行历史。
pub const WORKFLOW_LIST: SdkContract = SdkContract::v2("workflow.list")
    .get("/workflow/list")
    .internal()
    .auth(Auth::scope("workflows:read"))
    .query::<WorkflowListQuery>()
    .tags(&["workflow"])
    .summary("列出工作流运行历史")
    .returns(Response::json::<WorkflowListResponse200>(
        200,
        "WorkflowRunsListResponse",
        "工作流运行历史列表",
    ));
