use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::command::CommandInfo;
use extension_management_contracts::extensions::CommandNameParams;
use extension_management_contracts::extensions::{CommandAllResponse200, CommandRemoveResponse200};

pub const COMMAND_DETAIL: Contract = Contract {
    id: "command.detail",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "CommandInfo",
    method: "GET",
    path: "/command/{name}",
    tags: &["command"],
    summary: "Get one prompt command",
    description: Some(
        "Returns the command's metadata only; the body is loaded when the command runs.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:read"),
    },
    paramsSchema: Some(Schema::of::<CommandNameParams>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "The command",
        schema: Some(Schema::of::<CommandInfo>()),
    },
    capability: Capability {
        resource: "command",
        action: "get",
    },
};

pub const COMMAND_ALL: Contract = Contract {
    id: "command.list-all",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "CommandAllResponse",
    method: "GET",
    // 复数路径：`/command/{name}` 是合法命令名的详情入口，静态的
    // `/command/all` 会抢先匹配，让名为 `all` 的命令无法查看和删除。
    path: "/commands",
    tags: &["command"],
    summary: "List installed and marketplace commands",
    description: Some("`market_commands` is empty until the marketplace is delivered."),
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Installed and marketplace commands",
        schema: Some(Schema::of::<CommandAllResponse200>()),
    },
    capability: Capability {
        resource: "command",
        action: "list",
    },
};

pub const COMMAND_REMOVE: Contract = Contract {
    id: "command.remove",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "CommandRemoveResponse",
    method: "DELETE",
    path: "/command/{name}",
    tags: &["command"],
    summary: "Delete a prompt command",
    description: Some(
        "Removes the backing file. Marketplace and plugin sources are not deletable.",
    ),
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: Some(Schema::of::<CommandNameParams>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Removal receipt",
        schema: Some(Schema::of::<CommandRemoveResponse200>()),
    },
    capability: Capability {
        resource: "command",
        action: "remove",
    },
};
