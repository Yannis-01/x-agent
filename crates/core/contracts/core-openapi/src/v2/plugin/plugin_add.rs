use crate::{Auth, Body, Response, SdkContract};
use extension_management_contracts::requests::plugin::PluginAddBody;
use extension_management_contracts::responses::plugin::PluginAddResponse200;

pub const PLUGIN_ADD: SdkContract = SdkContract::v2("plugin.add")
    .post("/plugin/add")
    .public()
    .auth(Auth::root())
    .body(Body::required_json::<PluginAddBody>("PluginAddRequest"))
    .tags(&["plugin"])
    .summary("安装插件")
    .returns(Response::json::<PluginAddResponse200>(
        200,
        "PluginAddResponse",
        "安装结果",
    ));
