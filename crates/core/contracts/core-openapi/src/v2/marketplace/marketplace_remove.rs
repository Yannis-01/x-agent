use crate::{Auth, Response, SdkContract};
use core_wire::requests::marketplace::MarketplaceRemovePath;
use core_wire::responses::marketplace::MarketplaceRemoveResponse200;

/// `DELETE /marketplaces/{marketplaceName}` — 移除市场源。
pub const MARKETPLACE_REMOVE: SdkContract = SdkContract::v2("marketplace.remove")
    .delete("/marketplaces/{marketplaceName}")
    .internal()
    .auth(Auth::root())
    .path_params::<MarketplaceRemovePath>()
    .tags(&["marketplace"])
    .summary("移除市场源")
    .description("从已知市场列表中移除指定市场，同时清理缓存文件和 settings.json 中的相关条目。")
    .returns(Response::json::<MarketplaceRemoveResponse200>(
        200,
        "MarketplaceRemoveResponse",
        "移除结果",
    ));
