use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::global::GlobalConfigUpdateBody;
use core_wire::responses::global::GlobalConfigUpdateResponse200;

pub const GLOBAL_CONFIG_UPDATE: Contract = Contract {
    id: "global.config.update",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<GlobalConfigUpdateBody>("ConfigPatch", true),
    responseType: "ConfigInfo",
    method: "PATCH",
    path: "/global/config",
    tags: &["global"],
    summary: "Patch global config adapter",
    description: Some(
        "Updates global config info and triggers lifecycle side effects when changed.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("config:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Patched global config adapter response",
        schema: Some(Schema::of::<GlobalConfigUpdateResponse200>()),
    },
    capability: Capability {
        resource: "global",
        action: "config.update",
    },
};
