use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::marketplace::MarketplaceRefreshPath;
use core_wire::responses::marketplace::MarketplaceRefreshResponse200;

/// `POST /marketplaces/{marketplaceName}/refresh` — 刷新市场源。
pub const MARKETPLACE_REFRESH: Contract = Contract {
    id: "marketplace.refresh",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "MarketplaceRefreshResponse",
    method: "POST",
    path: "/marketplaces/{marketplaceName}/refresh",
    tags: &["marketplace"],
    summary: "刷新市场源",
    description: Some(
        "从上游重新拉取市场内容并更新本地缓存。对 git 源执行 git pull，对 URL 源重新下载 JSON。",
    ),
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: Some(Schema::derived::<MarketplaceRefreshPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "刷新结果",
        schema: Some(Schema::derived::<MarketplaceRefreshResponse200>()),
    },
    capability: Capability {
        resource: "marketplace",
        action: "refresh",
    },
};
