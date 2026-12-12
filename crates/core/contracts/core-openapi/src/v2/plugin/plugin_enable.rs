use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::plugin::PluginEnableRequest;
use core_wire::responses::plugin::PluginEnableResponse;

/// `POST /plugin/enable` — 启用或禁用插件。
pub const PLUGIN_ENABLE: SdkContract = SdkContract::v2("plugin.enable")
    .post("/plugin/enable")
    .public()
    .auth(Auth::root())
    .body(Body::required_json::<PluginEnableRequest>(
        "PluginEnableRequest",
    ))
    .tags(&["plugin"])
    .summary("启用或禁用插件")
    .returns(Response::json::<PluginEnableResponse>(
        200,
        "PluginEnableResponse",
        "启用/禁用结果",
    ));
