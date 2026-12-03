use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use extension_management_contracts::requests::plugin::PluginRemovePath;
use extension_management_contracts::requests::plugin::PluginRemoveQuery;
use extension_management_contracts::responses::plugin::PluginRemoveResponse200;

pub const PLUGIN_REMOVE: Contract = Contract {
    id: "plugin.remove",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "PluginRemoveResponse",
    method: "DELETE",
    path: "/plugin/{pluginId}",
    tags: &["plugin"],
    summary: "卸载插件",
    description: None,
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: Some(Schema::of::<PluginRemovePath>()),
    querySchema: Some(Schema::of::<PluginRemoveQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "卸载结果",
        schema: Some(Schema::of::<PluginRemoveResponse200>()),
    },
    capability: Capability {
        resource: "plugin",
        action: "remove",
    },
};
