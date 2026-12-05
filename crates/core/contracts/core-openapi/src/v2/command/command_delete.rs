use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::command::CommandDeletePath;
use core_wire::requests::command::CommandDeleteQuery;
use core_wire::responses::command::CommandDeleteResponse200;

/// `DELETE /command/{commandId}` — Delete command.
pub const COMMAND_DELETE: Contract = Contract {
    id: "command.delete",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "CommandDeleteResponse",
    method: "DELETE",
    path: "/command/{commandId}",
    tags: &["command"],
    summary: "Delete command",
    description: Some(
        "删除指定的自定义 slash command。支持用户级和项目级两种作用域。成功删除后清除缓存并标记为 disabled。",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:write"),
    },
    paramsSchema: Some(Schema::derived::<CommandDeletePath>()),
    querySchema: Some(Schema::derived::<CommandDeleteQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "删除成功，返回被删除文件路径",
        schema: Some(Schema::derived::<CommandDeleteResponse200>()),
    },
    capability: Capability {
        resource: "command",
        action: "delete",
    },
};
