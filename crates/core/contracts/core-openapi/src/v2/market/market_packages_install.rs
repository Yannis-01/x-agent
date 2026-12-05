use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::market::MarketPackagesInstallBody;
use core_wire::responses::market::MarketPackagesInstallResponse200;

/// `POST /market/packages/install` — 安装指定插件包。
pub const MARKET_PACKAGES_INSTALL: Contract = Contract {
    id: "market.packages.install",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<MarketPackagesInstallBody>(
        "MarketPackageInstallRequest",
        true,
    ),
    responseType: "MarketPackageInstallResponse",
    method: "POST",
    path: "/market/packages/install",
    tags: &["market"],
    summary: "安装指定插件包",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("market:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "安装结果",
        schema: Some(Schema::derived::<MarketPackagesInstallResponse200>()),
    },
    capability: Capability {
        resource: "market",
        action: "install",
    },
};
