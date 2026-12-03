use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use extension_management_contracts::requests::plugin::PluginAddBody;
use extension_management_contracts::responses::plugin::PluginAddResponse200;

pub const PLUGIN_ADD: Contract = Contract {
    id: "plugin.add",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<PluginAddBody>("PluginAddRequest", true),
    responseType: "PluginAddResponse",
    method: "POST",
    path: "/plugin/add",
    tags: &["plugin"],
    summary: "安装插件",
    description: None,
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "安装结果",
        schema: Some(Schema::of::<PluginAddResponse200>()),
    },
    capability: Capability {
        resource: "plugin",
        action: "add",
    },
};
