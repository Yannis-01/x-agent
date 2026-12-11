use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::marketplace::MarketplaceAutoUpdateRequest;
use core_wire::requests::marketplace::MarketplaceDetailPath;
use core_wire::responses::marketplace::MarketplaceAutoUpdateResponse;

/// `PATCH /marketplaces/{marketplaceName}/auto-update` — 设置市场自动更新开关。
pub const MARKETPLACE_AUTO_UPDATE: Contract = Contract {
    id: "marketplace.auto_update",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<MarketplaceAutoUpdateRequest>(
        "MarketplaceAutoUpdateRequest",
        true,
    ),
    responseType: "MarketplaceAutoUpdateResponse",
    method: "PATCH",
    path: "/marketplaces/{marketplaceName}/auto-update",
    tags: &["marketplace"],
    summary: "设置市场自动更新开关",
    description: Some(
        "设置市场的启动时自动更新开关。启用后，市场及其已安装插件在 CLI 启动时自动从上游拉取最新内容。",
    ),
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: Some(Schema::of::<MarketplaceDetailPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "设置结果",
        schema: Some(Schema::of::<MarketplaceAutoUpdateResponse>()),
    },
    capability: Capability {
        resource: "marketplace",
        action: "auto_update",
    },
};
