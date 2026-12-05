use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::marketplace::MarketplacePluginDetailPath;
use core_wire::responses::marketplace::MarketplacePluginDetailResponse200;

/// `GET /marketplaces/{marketplaceName}/plugins/{pluginName}` — 获取市场内单个插件详情。
pub const MARKETPLACE_PLUGIN_DETAIL: Contract = Contract {
    id: "marketplace.plugin.detail",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "MarketplacePluginDetailResponse",
    method: "GET",
    path: "/marketplaces/{marketplaceName}/plugins/{pluginName}",
    tags: &["marketplace"],
    summary: "获取市场内单个插件详情",
    description: Some(
        "返回市场内指定插件的详情，包含来源位置、清单元数据、分类标签等。清单完整字段不在详情中返回。",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("extensions:read"),
    },
    paramsSchema: Some(Schema::derived::<MarketplacePluginDetailPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "插件详情",
        schema: Some(Schema::derived::<MarketplacePluginDetailResponse200>()),
    },
    capability: Capability {
        resource: "marketplace",
        action: "plugin-detail",
    },
};
