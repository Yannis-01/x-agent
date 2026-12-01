use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::server::ServerReloadBody;
use core_wire::requests::server::ServerReloadQuery;
use core_wire::responses::server::ServerReloadResponse200;

pub const SERVER_RELOAD: Contract = Contract {
    id: "server.reload",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<ServerReloadBody>("ReloadRequest", true),
    responseType: "ReloadResult",
    method: "POST",
    path: "/server/reload",
    tags: &["server"],
    summary: "重新加载扩展",
    description: Some(
        "重新加载扩展配置（skills/commands、MCP 服务器、插件）。支持按 scope（user/project/all）和类型过滤。全部成功返回 200，部分失败返回 207，全部失败返回 500，若正在重新加载中则返回 409。",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("server:write"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<ServerReloadQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "按类型的重新加载结果状态",
        schema: Some(Schema::of::<ServerReloadResponse200>()),
    },
    capability: Capability {
        resource: "server",
        action: "reload",
    },
};
