use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::global::GlobalConfigGetResponse200;

pub const GLOBAL_CONFIG_GET: Contract = Contract {
    id: "global.config.get",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "ConfigInfo",
    method: "GET",
    path: "/global/config",
    tags: &["global"],
    summary: "Get global config adapter",
    description: Some("Returns global config info."),
    auth: Auth {
        kind: "scope",
        scope: Some("config:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Global config adapter response",
        schema: Some(Schema::of::<GlobalConfigGetResponse200>()),
    },
    capability: Capability {
        resource: "global",
        action: "config.get",
    },
};
