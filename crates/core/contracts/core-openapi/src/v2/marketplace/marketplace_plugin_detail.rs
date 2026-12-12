use crate::{Auth, Response, SdkContract};
use core_wire::requests::marketplace::MarketplacePluginDetailPath;
use core_wire::responses::marketplace::MarketplacePluginDetailResponse200;

/// `GET /marketplaces/{marketplaceName}/plugins/{pluginName}` — 获取市场内单个插件详情。
pub const MARKETPLACE_PLUGIN_DETAIL: SdkContract = SdkContract::v2("marketplace.plugin.detail")
    .get("/marketplaces/{marketplaceName}/plugins/{pluginName}")
    .internal()
    .auth(Auth::scope("extensions:read"))
    .path_params::<MarketplacePluginDetailPath>()
    .tags(&["marketplace"])
    .capability("marketplace", "plugin-detail")
    .summary("获取市场内单个插件详情")
    .description("返回市场内指定插件的详情，包含来源位置、清单元数据、分类标签等。清单完整字段不在详情中返回。")
    .returns(Response::json::<MarketplacePluginDetailResponse200>(200, "MarketplacePluginDetailResponse", "插件详情"));
