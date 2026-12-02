use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::config::ConfigUpdateBody;
use core_wire::requests::config::ConfigUpdateQuery;
use core_wire::responses::config::ConfigUpdateResponse200;

pub const CONFIG_UPDATE: Contract = Contract {
    id: "config.update",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<ConfigUpdateBody>("ConfigPatch", true),
    responseType: "ConfigInfo",
    method: "PATCH",
    path: "/config",
    tags: &["config"],
    summary: "Patch workspace config",
    description: Some(
        "Updates workspace-level config (writes to <project>/.cac/settings.json) and disposes the workspace instance so the next access reloads from disk. Supports directory/workspace query for workspace-scoped config isolation.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("config:write"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<ConfigUpdateQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Patched workspace config",
        schema: Some(Schema::of::<ConfigUpdateResponse200>()),
    },
    capability: Capability {
        resource: "config",
        action: "update",
    },
};
