use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use extension_management_contracts::requests::plugin::PluginListQuery;
use extension_management_contracts::responses::plugin::PluginListResponse200;

pub const PLUGIN_LIST: Contract = Contract {
    id: "plugin.list",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "PluginListResponse",
    method: "GET",
    path: "/plugin",
    tags: &["plugin"],
    summary: "列出已安装插件",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<PluginListQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "已安装插件列表",
        schema: Some(Schema::for_alias::<PluginListResponse200, _>(
            extension_management_contracts::responses::plugin::PluginListResponseSchema,
        )),
    },
    capability: Capability {
        resource: "plugin",
        action: "list",
    },
};
