use crate::{Auth, Response, SdkContract};
use core_wire::responses::marketplace::MarketplaceListResponse200;

/// `GET /marketplaces` — 列出所有已注册的市场摘要。
pub const MARKETPLACE_LIST: SdkContract = SdkContract::v2("marketplace.list")
    .get("/marketplaces")
    .internal()
    .auth(Auth::scope("extensions:read"))
    .tags(&["marketplace"])
    .summary("列出所有已注册的市场摘要")
    .description("返回已知市场列表，每个市场摘要包含名称、来源、缓存路径、刷新时间和自动更新开关。不含插件嵌套。")
    .returns(Response::json::<MarketplaceListResponse200>(200, "MarketplaceListResponse", "已注册市场摘要列表"));
