use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::marketplace::MarketplaceDetailPath;
use core_wire::responses::marketplace::MarketplaceDetailResponse200;

/// `GET /marketplaces/{marketplaceName}` — 获取单个市场详情（含插件精简列表）。
pub const MARKETPLACE_DETAIL: Contract = Contract {
    id: "marketplace.detail",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "MarketplaceDetailResponse",
    method: "GET",
    path: "/marketplaces/{marketplaceName}",
    tags: &["marketplace"],
    summary: "获取单个市场详情（含插件精简列表）",
    description: Some(
        "返回指定市场的详情，包含市场元数据（owner/description/version）和 plugins 子实体精简列表。",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("extensions:read"),
    },
    paramsSchema: Some(Schema::derived::<MarketplaceDetailPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "市场详情（含插件精简列表）",
        schema: Some(Schema::derived::<MarketplaceDetailResponse200>()),
    },
    capability: Capability {
        resource: "marketplace",
        action: "detail",
    },
};
