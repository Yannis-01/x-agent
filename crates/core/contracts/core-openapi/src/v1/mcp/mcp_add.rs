use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use extension_management_contracts::requests::mcp::McpAddBody;
use extension_management_contracts::requests::mcp::McpAddQuery;
use extension_management_contracts::responses::mcp::McpAddResponse200;

pub const MCP_ADD: Contract = Contract {
    id: "mcp.add",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<McpAddBody>("McpAddRequest", true),
    responseType: "McpAddResponse",
    method: "POST",
    path: "/mcp",
    tags: &["mcp"],
    summary: "添加 MCP 服务器",
    description: Some(
        "添加 MCP 服务器。使用 source=\"market\" 从 AI Market 添加（等效于 CLI `mcp add <mcp-id>`），或使用 source=\"config\" 传入完整配置对象添加（等效于 CLI `mcp add-json`）。",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("mcp:write"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<McpAddQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "MCP 服务器已添加",
        schema: Some(Schema::of::<McpAddResponse200>()),
    },
    capability: Capability {
        resource: "mcp",
        action: "add",
    },
};
