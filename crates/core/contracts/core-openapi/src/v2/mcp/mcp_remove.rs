use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use extension_management_contracts::requests::mcp::McpRemovePath;
use extension_management_contracts::requests::mcp::McpRemoveQuery;
use extension_management_contracts::responses::mcp::McpRemoveResponse200;

pub const MCP_REMOVE: Contract = Contract {
    id: "mcp.remove",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "DeleteResponse",
    method: "DELETE",
    path: "/mcp/{name}",
    tags: &["mcp"],
    summary: "移除 MCP 服务器",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("mcp:write"),
    },
    paramsSchema: Some(Schema::of::<McpRemovePath>()),
    querySchema: Some(Schema::of::<McpRemoveQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "已移除的 MCP 服务器",
        schema: Some(Schema::of::<McpRemoveResponse200>()),
    },
    capability: Capability {
        resource: "mcp",
        action: "remove",
    },
};
