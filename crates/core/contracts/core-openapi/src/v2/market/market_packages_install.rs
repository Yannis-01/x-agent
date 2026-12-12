use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::market::MarketPackagesInstallBody;
use core_wire::responses::market::MarketPackagesInstallResponse200;

/// `POST /market/packages/install` — 安装指定插件包。
pub const MARKET_PACKAGES_INSTALL: SdkContract = SdkContract::v2("market.packages.install")
    .post("/market/packages/install")
    .internal()
    .auth(Auth::scope("market:write"))
    .body(Body::required_json::<MarketPackagesInstallBody>(
        "MarketPackageInstallRequest",
    ))
    .tags(&["market"])
    .capability("market", "install")
    .summary("安装指定插件包")
    .returns(Response::json::<MarketPackagesInstallResponse200>(
        200,
        "MarketPackageInstallResponse",
        "安装结果",
    ));
