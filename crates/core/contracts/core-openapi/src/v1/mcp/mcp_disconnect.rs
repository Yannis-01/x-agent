use crate::{Auth, Response, Schema, SdkContract};
use extension_management_contracts::requests::mcp::McpDisconnectPath;
use extension_management_contracts::requests::mcp::McpDisconnectQuery;
use extension_management_contracts::responses::mcp::McpDisconnectResponse200V1;

pub const MCP_DISCONNECT: SdkContract = SdkContract::v1("mcp.disconnect")
    .post("/mcp/{name}/disconnect")
    .public()
    .auth(Auth::scope("mcp:write"))
    .path_params::<McpDisconnectPath>()
    .query::<McpDisconnectQuery>()
    .tags(&["mcp"])
    .summary("断开 MCP 服务器（v1：boolean）")
    .description("断开指定的 MCP 服务器连接。v1 返回 boolean（降级），v2 返回完整状态。")
    .returns(Response::json_schema(
        200,
        "BooleanResponse",
        "已断开的 MCP 服务器（v1：boolean 降级）",
        Schema::for_alias::<McpDisconnectResponse200V1, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        ),
    ));
