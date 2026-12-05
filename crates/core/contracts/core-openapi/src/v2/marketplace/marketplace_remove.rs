use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::marketplace::MarketplaceRemovePath;
use core_wire::responses::marketplace::MarketplaceRemoveResponse200;

/// `DELETE /marketplaces/{marketplaceName}` — 移除市场源。
pub const MARKETPLACE_REMOVE: Contract = Contract {
    id: "marketplace.remove",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "MarketplaceRemoveResponse",
    method: "DELETE",
    path: "/marketplaces/{marketplaceName}",
    tags: &["marketplace"],
    summary: "移除市场源",
    description: Some(
        "从已知市场列表中移除指定市场，同时清理缓存文件和 settings.json 中的相关条目。",
    ),
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: Some(Schema::derived::<MarketplaceRemovePath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "移除结果",
        schema: Some(Schema::derived::<MarketplaceRemoveResponse200>()),
    },
    capability: Capability {
        resource: "marketplace",
        action: "remove",
    },
};
