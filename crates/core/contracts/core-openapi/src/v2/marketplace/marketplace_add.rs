use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::marketplace::MarketplaceAddBody;
use core_wire::responses::marketplace::MarketplaceAddResponse200;

/// `POST /marketplaces` — 添加市场源。
pub const MARKETPLACE_ADD: SdkContract = SdkContract::v2("marketplace.add")
    .post("/marketplaces")
    .internal()
    .auth(Auth::root())
    .body(Body::required_json::<MarketplaceAddBody>("MarketplaceAddRequest"))
    .tags(&["marketplace"])
    .summary("添加市场源")
    .description("从 URL、GitHub 仓库简写、git URL 或本地路径添加市场源。source 为原始字符串，由服务端 parseMarketplaceInput 解析。")
    .returns(Response::json::<MarketplaceAddResponse200>(200, "MarketplaceAddResponse", "添加结果"));
