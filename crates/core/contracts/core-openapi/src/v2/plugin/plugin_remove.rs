use crate::{Auth, Response, SdkContract};
use extension_management_contracts::requests::plugin::PluginRemovePath;
use extension_management_contracts::requests::plugin::PluginRemoveQuery;
use extension_management_contracts::responses::plugin::PluginRemoveResponse200;

pub const PLUGIN_REMOVE: SdkContract = SdkContract::v2("plugin.remove")
    .delete("/plugin/{pluginId}")
    .public()
    .auth(Auth::root())
    .path_params::<PluginRemovePath>()
    .query::<PluginRemoveQuery>()
    .tags(&["plugin"])
    .summary("卸载插件")
    .returns(Response::json::<PluginRemoveResponse200>(
        200,
        "PluginRemoveResponse",
        "卸载结果",
    ));
