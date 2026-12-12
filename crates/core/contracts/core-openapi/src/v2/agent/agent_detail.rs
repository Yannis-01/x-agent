use crate::{Auth, Response, SdkContract};
use core_wire::requests::agent::AgentDetailPath;
use core_wire::requests::agent::AgentDetailQuery;
use core_wire::responses::agent::AgentDetailResponse200;

/// `GET /agent/{agentId}/detail` — 获取指定 Agent 完整详情。
pub const AGENT_DETAIL: SdkContract = SdkContract::v2("agent.detail")
    .get("/agent/{agentId}/detail")
    .internal()
    .auth(Auth::scope("discovery:read"))
    .path_params::<AgentDetailPath>()
    .query::<AgentDetailQuery>()
    .tags(&["agent"])
    .summary("获取指定 Agent 完整详情")
    .returns(Response::json::<AgentDetailResponse200>(
        200,
        "AgentDetailResponse",
        "Agent 详情",
    ));
