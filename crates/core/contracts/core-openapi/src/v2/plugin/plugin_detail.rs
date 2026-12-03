use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use extension_management_contracts::requests::plugin::PluginDetailPath;
use extension_management_contracts::requests::plugin::PluginDetailQuery;
use extension_management_contracts::responses::plugin::PluginDetailResponse200;

pub const PLUGIN_DETAIL: Contract = Contract {
    id: "plugin.detail",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "PluginDetailResponse",
    method: "GET",
    path: "/plugin/{pluginId}",
    tags: &["plugin"],
    summary: "查询插件详情",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:read"),
    },
    paramsSchema: Some(Schema::of::<PluginDetailPath>()),
    querySchema: Some(Schema::of::<PluginDetailQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "插件详情",
        schema: Some(Schema::of::<PluginDetailResponse200>()),
    },
    capability: Capability {
        resource: "plugin",
        action: "detail",
    },
};
