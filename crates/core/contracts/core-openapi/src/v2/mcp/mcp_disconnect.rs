use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::mcp::McpDisconnectPath;
use core_wire::requests::mcp::McpDisconnectQuery;
use core_wire::responses::mcp::McpDisconnectResponse200V2;

pub const MCP_DISCONNECT: Contract = Contract {
    id: "mcp.disconnect",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "McpDisconnectResponse",
    method: "POST",
    path: "/mcp/{name}/disconnect",
    tags: &["mcp"],
    summary: "断开 MCP 服务器（v2：完整状态）",
    description: Some("断开指定的 MCP 服务器连接。v2 返回完整状态信息（不降级为 boolean）。"),
    auth: Auth {
        kind: "scope",
        scope: Some("mcp:write"),
    },
    paramsSchema: Some(Schema::of::<McpDisconnectPath>()),
    querySchema: Some(Schema::of::<McpDisconnectQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "已断开的 MCP 服务器（v2：完整状态）",
        schema: Some(Schema::of::<McpDisconnectResponse200V2>()),
    },
    capability: Capability {
        resource: "mcp",
        action: "disconnect",
    },
};
