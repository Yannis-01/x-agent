use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::plugin::PluginEnableRequest;
use core_wire::responses::plugin::PluginEnableResponse;

/// `POST /plugin/enable` — 启用或禁用插件。
pub const PLUGIN_ENABLE: Contract = Contract {
    id: "plugin.enable",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<PluginEnableRequest>("PluginEnableRequest", true),
    responseType: "PluginEnableResponse",
    method: "POST",
    path: "/plugin/enable",
    tags: &["plugin"],
    summary: "启用或禁用插件",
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
        description: "启用/禁用结果",
        schema: Some(Schema::of::<PluginEnableResponse>()),
    },
    capability: Capability {
        resource: "plugin",
        action: "enable",
    },
};
