use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use extension_management_contracts::requests::mcp::McpDisconnectPath;
use extension_management_contracts::requests::mcp::McpDisconnectQuery;
use extension_management_contracts::responses::mcp::McpDisconnectResponse200V1;

pub const MCP_DISCONNECT: Contract = Contract {
    id: "mcp.disconnect",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "BooleanResponse",
    method: "POST",
    path: "/mcp/{name}/disconnect",
    tags: &["mcp"],
    summary: "断开 MCP 服务器（v1：boolean）",
    description: Some("断开指定的 MCP 服务器连接。v1 返回 boolean（降级），v2 返回完整状态。"),
    auth: Auth {
        kind: "scope",
        scope: Some("mcp:write"),
    },
    paramsSchema: Some(Schema::of::<McpDisconnectPath>()),
    querySchema: Some(Schema::of::<McpDisconnectQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "已断开的 MCP 服务器（v1：boolean 降级）",
        schema: Some(Schema::for_alias::<McpDisconnectResponse200V1, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        )),
    },
    capability: Capability {
        resource: "mcp",
        action: "disconnect",
    },
};
