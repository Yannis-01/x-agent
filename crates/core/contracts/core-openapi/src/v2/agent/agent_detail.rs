use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::agent::AgentDetailPath;
use core_wire::requests::agent::AgentDetailQuery;
use core_wire::responses::agent::AgentDetailResponse200;

/// `GET /agent/{agentId}/detail` — 获取指定 Agent 完整详情。
pub const AGENT_DETAIL: Contract = Contract {
    id: "agent.detail",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "AgentDetailResponse",
    method: "GET",
    path: "/agent/{agentId}/detail",
    tags: &["agent"],
    summary: "获取指定 Agent 完整详情",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:read"),
    },
    paramsSchema: Some(Schema::derived::<AgentDetailPath>()),
    querySchema: Some(Schema::derived::<AgentDetailQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Agent 详情",
        schema: Some(Schema::derived::<AgentDetailResponse200>()),
    },
    capability: Capability {
        resource: "agent",
        action: "detail",
    },
};
