use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::marketplace::MarketplaceListResponse200;

/// `GET /marketplaces` — 列出所有已注册的市场摘要。
pub const MARKETPLACE_LIST: Contract = Contract {
    id: "marketplace.list",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "MarketplaceListResponse",
    method: "GET",
    path: "/marketplaces",
    tags: &["marketplace"],
    summary: "列出所有已注册的市场摘要",
    description: Some(
        "返回已知市场列表，每个市场摘要包含名称、来源、缓存路径、刷新时间和自动更新开关。不含插件嵌套。",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("extensions:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "已注册市场摘要列表",
        schema: Some(Schema::derived::<MarketplaceListResponse200>()),
    },
    capability: Capability {
        resource: "marketplace",
        action: "list",
    },
};
