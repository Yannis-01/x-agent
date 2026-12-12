use crate::{Auth, Response, SdkContract};
use core_wire::requests::workflow::WorkflowSkipAgentPath;
use core_wire::responses::workflow::WorkflowSkipAgentResponse200;

/// `POST /workflow/{runId}/agents/{agentId}/skip` — 跳过工作流中的指定 Agent。
pub const WORKFLOW_SKIP_AGENT: SdkContract = SdkContract::v2("workflow.skipAgent")
    .post("/workflow/{runId}/agents/{agentId}/skip")
    .internal()
    .auth(Auth::scope("workflows:write"))
    .path_params::<WorkflowSkipAgentPath>()
    .tags(&["workflow"])
    .capability("workflow", "write")
    .summary("跳过工作流中的指定 Agent")
    .returns(Response::json::<WorkflowSkipAgentResponse200>(
        200,
        "WorkflowSkipAgentResponse",
        "跳过结果",
    ));
