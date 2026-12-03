use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use extension_management_contracts::requests::mcp::McpConnectPath;
use extension_management_contracts::requests::mcp::McpConnectQuery;
use extension_management_contracts::responses::mcp::McpConnectResponse200V2;

pub const MCP_CONNECT: Contract = Contract {
    id: "mcp.connect",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "McpConnectResponse",
    method: "POST",
    path: "/mcp/{name}/connect",
    tags: &["mcp"],
    summary: "连接 MCP 服务器（v2：完整状态）",
    description: Some("连接（或重连）指定的 MCP 服务器。v2 返回完整状态信息（不降级为 boolean）。"),
    auth: Auth {
        kind: "scope",
        scope: Some("mcp:write"),
    },
    paramsSchema: Some(Schema::of::<McpConnectPath>()),
    querySchema: Some(Schema::of::<McpConnectQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "已连接的 MCP 服务器（v2：完整状态）",
        schema: Some(Schema::of::<McpConnectResponse200V2>()),
    },
    capability: Capability {
        resource: "mcp",
        action: "connect",
    },
};
