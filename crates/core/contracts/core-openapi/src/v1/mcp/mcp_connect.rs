use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use extension_management_contracts::requests::mcp::McpConnectPath;
use extension_management_contracts::requests::mcp::McpConnectQuery;
use extension_management_contracts::responses::mcp::McpConnectResponse200V1;

pub const MCP_CONNECT: Contract = Contract {
    id: "mcp.connect",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "BooleanResponse",
    method: "POST",
    path: "/mcp/{name}/connect",
    tags: &["mcp"],
    summary: "连接 MCP 服务器（v1：boolean）",
    description: Some(
        "连接（或重连）指定的 MCP 服务器。v1 返回 boolean（降级），v2 返回完整状态。",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("mcp:write"),
    },
    paramsSchema: Some(Schema::of::<McpConnectPath>()),
    querySchema: Some(Schema::of::<McpConnectQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "已连接的 MCP 服务器（v1：boolean 降级）",
        schema: Some(Schema::for_alias::<McpConnectResponse200V1, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        )),
    },
    capability: Capability {
        resource: "mcp",
        action: "connect",
    },
};
