use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::market::MarketAgentCenterUrlResponse200;

/// `GET /market/agent-center-url` — 获取 AgentCenter 门户 URL。
pub const MARKET_AGENT_CENTER_URL: Contract = Contract {
    id: "market.agent-center-url",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "AgentCenterUrlResponse",
    method: "GET",
    path: "/market/agent-center-url",
    tags: &["market"],
    summary: "获取 AgentCenter 门户 URL",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("market:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "AgentCenter 门户 URL（响应 DEVUC_ENV 环境切换）",
        schema: Some(Schema::derived::<MarketAgentCenterUrlResponse200>()),
    },
    capability: Capability {
        resource: "market",
        action: "list",
    },
};
