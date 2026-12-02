use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::mcp::McpStatusQuery;
use core_wire::responses::mcp::McpStatusResponse200;

pub const MCP_STATUS: Contract = Contract {
    id: "mcp.status",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "McpStatusDetailMap",
    method: "GET",
    path: "/mcp",
    tags: &["mcp"],
    summary: "获取 MCP 状态",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("mcp:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<McpStatusQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "MCP 服务器状态",
        schema: Some(Schema::for_alias::<McpStatusResponse200, _>(
            core_wire::responses::mcp::McpStatusDetailMapSchema,
        )),
    },
    capability: Capability {
        resource: "mcp",
        action: "status",
    },
};
