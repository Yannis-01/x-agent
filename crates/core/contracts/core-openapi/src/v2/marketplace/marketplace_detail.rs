use crate::{Auth, Response, SdkContract};
use core_wire::requests::marketplace::MarketplaceDetailPath;
use core_wire::responses::marketplace::MarketplaceDetailResponse200;

/// `GET /marketplaces/{marketplaceName}` — 获取单个市场详情（含插件精简列表）。
pub const MARKETPLACE_DETAIL: SdkContract = SdkContract::v2("marketplace.detail")
    .get("/marketplaces/{marketplaceName}")
    .internal()
    .auth(Auth::scope("extensions:read"))
    .path_params::<MarketplaceDetailPath>()
    .tags(&["marketplace"])
    .summary("获取单个市场详情（含插件精简列表）")
    .description("返回指定市场的详情，包含市场元数据（owner/description/version）和 plugins 子实体精简列表。")
    .returns(Response::json::<MarketplaceDetailResponse200>(200, "MarketplaceDetailResponse", "市场详情（含插件精简列表）"));
