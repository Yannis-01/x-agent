use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::command::CommandListAllQuery;
use core_wire::responses::command::CommandListAllResponse200;

/// `GET /command/all` — List all commands (local + plugin + extension).
pub const COMMAND_LIST_ALL: Contract = Contract {
    id: "command.listAll",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "CommandInfoArray",
    method: "GET",
    path: "/command/all",
    tags: &["command"],
    summary: "List all commands (local + plugin + extension)",
    description: Some(
        "合并返回本地 slash command、插件命令和 command.definitions 钩子扩展命令，按命令名去重后返回完整列表（本地优先）。与 command.list 的区别：list 默认仅返回本地命令（includeAll=true 时才返回全部），listAll 始终返回本地 + 插件 + 扩展的完整列表。",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<CommandListAllQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Commands (local + plugin + extension)",
        schema: Some(Schema::for_alias::<CommandListAllResponse200, _>(
            core_wire::responses::command::CommandInfoArraySchema,
        )),
    },
    capability: Capability {
        resource: "command",
        action: "list",
    },
};
