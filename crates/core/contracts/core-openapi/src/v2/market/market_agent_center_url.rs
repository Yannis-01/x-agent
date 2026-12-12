use crate::{Auth, Response, SdkContract};
use core_wire::responses::market::MarketAgentCenterUrlResponse200;

/// `GET /market/agent-center-url` — 获取 AgentCenter 门户 URL。
pub const MARKET_AGENT_CENTER_URL: SdkContract = SdkContract::v2("market.agent-center-url")
    .get("/market/agent-center-url")
    .internal()
    .auth(Auth::scope("market:read"))
    .tags(&["market"])
    .capability("market", "list")
    .summary("获取 AgentCenter 门户 URL")
    .returns(Response::json::<MarketAgentCenterUrlResponse200>(
        200,
        "AgentCenterUrlResponse",
        "AgentCenter 门户 URL（响应 DEVUC_ENV 环境切换）",
    ));
