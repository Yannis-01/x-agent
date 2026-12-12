use crate::{Auth, Response, SdkContract};
use core_wire::requests::workflow::WorkflowAbortPath;
use core_wire::responses::workflow::WorkflowAbortResponse200;

/// `POST /workflow/{runId}/abort` — 终止运行中的工作流。
pub const WORKFLOW_ABORT: SdkContract = SdkContract::v2("workflow.abort")
    .post("/workflow/{runId}/abort")
    .internal()
    .auth(Auth::scope("workflows:write"))
    .path_params::<WorkflowAbortPath>()
    .tags(&["workflow"])
    .capability("workflow", "write")
    .summary("终止运行中的工作流")
    .returns(Response::json::<WorkflowAbortResponse200>(
        200,
        "WorkflowAbortResponse",
        "终止结果",
    ));
