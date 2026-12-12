use crate::{Auth, Response, SdkContract};
use core_wire::requests::workflow::WorkflowRetryAgentPath;
use core_wire::responses::workflow::WorkflowRetryAgentResponse200;

/// `POST /workflow/{runId}/agents/{agentId}/retry` — 重试工作流中的指定 Agent。
pub const WORKFLOW_RETRY_AGENT: SdkContract = SdkContract::v2("workflow.retryAgent")
    .post("/workflow/{runId}/agents/{agentId}/retry")
    .internal()
    .auth(Auth::scope("workflows:write"))
    .path_params::<WorkflowRetryAgentPath>()
    .tags(&["workflow"])
    .capability("workflow", "write")
    .summary("重试工作流中的指定 Agent")
    .returns(Response::json::<WorkflowRetryAgentResponse200>(
        200,
        "WorkflowRetryAgentResponse",
        "重试结果",
    ));
