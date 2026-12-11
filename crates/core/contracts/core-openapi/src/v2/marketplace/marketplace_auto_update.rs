use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::marketplace::MarketplaceAutoUpdateRequest;
use core_wire::requests::marketplace::MarketplaceDetailPath;
use core_wire::responses::marketplace::MarketplaceAutoUpdateResponse;

/// `PATCH /marketplaces/{marketplaceName}/auto-update` — 设置市场自动更新开关。
pub const MARKETPLACE_AUTO_UPDATE: SdkContract = SdkContract::v2("marketplace.auto_update")
    .patch("/marketplaces/{marketplaceName}/auto-update")
    .public()
    .auth(Auth::root())
    .path_params::<MarketplaceDetailPath>()
    .body(Body::required_json::<MarketplaceAutoUpdateRequest>("MarketplaceAutoUpdateRequest"))
    .tags(&["marketplace"])
    .summary("设置市场自动更新开关")
    .description("设置市场的启动时自动更新开关。启用后，市场及其已安装插件在 CLI 启动时自动从上游拉取最新内容。")
    .returns(Response::json::<MarketplaceAutoUpdateResponse>(200, "MarketplaceAutoUpdateResponse", "设置结果"));
