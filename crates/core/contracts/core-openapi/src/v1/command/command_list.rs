use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::command::CommandListQuery;
use core_wire::responses::command::CommandListResponse200;

pub const COMMAND_LIST: Contract = Contract {
    id: "command.list",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "CommandInfoArray",
    method: "GET",
    path: "/command",
    tags: &["command"],
    summary: "List commands",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<CommandListQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Commands",
        schema: Some(Schema::for_alias::<CommandListResponse200, _>(
            core_wire::responses::command::CommandInfoArraySchema,
        )),
    },
    capability: Capability {
        resource: "command",
        action: "list",
    },
};
