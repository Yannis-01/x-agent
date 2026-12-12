use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::workflow::WorkflowRunBody;
use core_wire::requests::workflow::WorkflowRunPath;
use core_wire::responses::workflow::WorkflowRunResponse200;

/// `POST /workflow/{workflowName}/run` — 运行指定工作流。
pub const WORKFLOW_RUN: SdkContract = SdkContract::v2("workflow.run")
    .post("/workflow/{workflowName}/run")
    .internal()
    .auth(Auth::scope("workflows:write"))
    .path_params::<WorkflowRunPath>()
    .body(Body::required_json::<WorkflowRunBody>("WorkflowRunBody"))
    .tags(&["workflow"])
    .summary("运行指定工作流")
    .returns(Response::json::<WorkflowRunResponse200>(
        200,
        "WorkflowRunResponse",
        "工作流已提交执行",
    ));
