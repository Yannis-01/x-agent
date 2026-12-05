use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::market::MarketPackagesListQuery;
use core_wire::responses::market::MarketPackagesListResponse200;

/// `GET /market/packages` — 列出所有已知市场的插件包。
pub const MARKET_PACKAGES_LIST: Contract = Contract {
    id: "market.packages.list",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "MarketPackageListResponse",
    method: "GET",
    path: "/market/packages",
    tags: &["market"],
    summary: "列出所有已知市场的插件包",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("market:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<MarketPackagesListQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "市场包列表",
        schema: Some(Schema::derived::<MarketPackagesListResponse200>()),
    },
    capability: Capability {
        resource: "market",
        action: "list",
    },
};
