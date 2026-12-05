use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::marketplace::MarketplaceAddBody;
use core_wire::responses::marketplace::MarketplaceAddResponse200;

/// `POST /marketplaces` — 添加市场源。
pub const MARKETPLACE_ADD: Contract = Contract {
    id: "marketplace.add",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<MarketplaceAddBody>("MarketplaceAddRequest", true),
    responseType: "MarketplaceAddResponse",
    method: "POST",
    path: "/marketplaces",
    tags: &["marketplace"],
    summary: "添加市场源",
    description: Some(
        "从 URL、GitHub 仓库简写、git URL 或本地路径添加市场源。source 为原始字符串，由服务端 parseMarketplaceInput 解析。",
    ),
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "添加结果",
        schema: Some(Schema::derived::<MarketplaceAddResponse200>()),
    },
    capability: Capability {
        resource: "marketplace",
        action: "add",
    },
};
