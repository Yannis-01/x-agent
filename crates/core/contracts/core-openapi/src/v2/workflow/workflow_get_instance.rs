use crate::{Auth, Response, SdkContract};
use core_wire::requests::workflow::WorkflowGetInstancePath;
use core_wire::requests::workflow::WorkflowGetInstanceQuery;
use core_wire::responses::workflow::WorkflowGetInstanceResponse200;

/// `GET /workflow/{runId}` — 获取工作流运行详情。
pub const WORKFLOW_GET_INSTANCE: SdkContract = SdkContract::v2("workflow.getInstance")
    .get("/workflow/{runId}")
    .internal()
    .auth(Auth::scope("workflows:read"))
    .path_params::<WorkflowGetInstancePath>()
    .query::<WorkflowGetInstanceQuery>()
    .tags(&["workflow"])
    .capability("workflow", "read")
    .summary("获取工作流运行详情")
    .returns(Response::json::<WorkflowGetInstanceResponse200>(
        200,
        "WorkflowRunDetail",
        "工作流运行详情（含阶段、日志、预算、进度等）",
    ));
