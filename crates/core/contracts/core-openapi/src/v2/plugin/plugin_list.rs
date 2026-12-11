use crate::{Auth, Response, Schema, SdkContract};
use extension_management_contracts::requests::plugin::PluginListQuery;
use extension_management_contracts::responses::plugin::PluginListResponse200;

pub const PLUGIN_LIST: SdkContract = SdkContract::v2("plugin.list")
    .get("/plugin")
    .public()
    .auth(Auth::scope("discovery:read"))
    .query::<PluginListQuery>()
    .tags(&["plugin"])
    .summary("列出已安装插件")
    .returns(Response::json_schema(
        200,
        "PluginListResponse",
        "已安装插件列表",
        Schema::for_alias::<PluginListResponse200, _>(
            extension_management_contracts::responses::plugin::PluginListResponseSchema,
        ),
    ));
