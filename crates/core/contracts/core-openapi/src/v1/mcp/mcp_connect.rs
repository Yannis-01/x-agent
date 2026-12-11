use crate::{Auth, Response, Schema, SdkContract};
use extension_management_contracts::requests::mcp::McpConnectPath;
use extension_management_contracts::requests::mcp::McpConnectQuery;
use extension_management_contracts::responses::mcp::McpConnectResponse200V1;

pub const MCP_CONNECT: SdkContract = SdkContract::v1("mcp.connect")
    .post("/mcp/{name}/connect")
    .public()
    .auth(Auth::scope("mcp:write"))
    .path_params::<McpConnectPath>()
    .query::<McpConnectQuery>()
    .tags(&["mcp"])
    .summary("连接 MCP 服务器（v1：boolean）")
    .description("连接（或重连）指定的 MCP 服务器。v1 返回 boolean（降级），v2 返回完整状态。")
    .returns(Response::json_schema(
        200,
        "BooleanResponse",
        "已连接的 MCP 服务器（v1：boolean 降级）",
        Schema::for_alias::<McpConnectResponse200V1, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        ),
    ));
