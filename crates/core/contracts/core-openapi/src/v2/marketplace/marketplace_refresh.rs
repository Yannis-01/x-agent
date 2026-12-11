use crate::{Auth, Response, SdkContract};
use core_wire::requests::marketplace::MarketplaceRefreshPath;
use core_wire::responses::marketplace::MarketplaceRefreshResponse200;

/// `POST /marketplaces/{marketplaceName}/refresh` — 刷新市场源。
pub const MARKETPLACE_REFRESH: SdkContract = SdkContract::v2("marketplace.refresh")
    .post("/marketplaces/{marketplaceName}/refresh")
    .internal()
    .auth(Auth::root())
    .path_params::<MarketplaceRefreshPath>()
    .tags(&["marketplace"])
    .summary("刷新市场源")
    .description(
        "从上游重新拉取市场内容并更新本地缓存。对 git 源执行 git pull，对 URL 源重新下载 JSON。",
    )
    .returns(Response::json::<MarketplaceRefreshResponse200>(
        200,
        "MarketplaceRefreshResponse",
        "刷新结果",
    ));
