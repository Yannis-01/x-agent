use crate::{Auth, Response, SdkContract};
use core_wire::requests::market::MarketPackagesListQuery;
use core_wire::responses::market::MarketPackagesListResponse200;

/// `GET /market/packages` — 列出所有已知市场的插件包。
pub const MARKET_PACKAGES_LIST: SdkContract = SdkContract::v2("market.packages.list")
    .get("/market/packages")
    .internal()
    .auth(Auth::scope("market:read"))
    .query::<MarketPackagesListQuery>()
    .tags(&["market"])
    .capability("market", "list")
    .summary("列出所有已知市场的插件包")
    .returns(Response::json::<MarketPackagesListResponse200>(
        200,
        "MarketPackageListResponse",
        "市场包列表",
    ));
