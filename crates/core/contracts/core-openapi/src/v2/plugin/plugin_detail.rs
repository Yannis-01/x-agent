use crate::{Auth, Response, SdkContract};
use extension_management_contracts::requests::plugin::PluginDetailPath;
use extension_management_contracts::requests::plugin::PluginDetailQuery;
use extension_management_contracts::responses::plugin::PluginDetailResponse200;

pub const PLUGIN_DETAIL: SdkContract = SdkContract::v2("plugin.detail")
    .get("/plugin/{pluginId}")
    .public()
    .auth(Auth::scope("discovery:read"))
    .path_params::<PluginDetailPath>()
    .query::<PluginDetailQuery>()
    .tags(&["plugin"])
    .summary("查询插件详情")
    .returns(Response::json::<PluginDetailResponse200>(
        200,
        "PluginDetailResponse",
        "插件详情",
    ));
