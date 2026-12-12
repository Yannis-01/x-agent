use crate::{Auth, Response, SdkContract};
use extension_management_contracts::requests::mcp::McpDisconnectPath;
use extension_management_contracts::requests::mcp::McpDisconnectQuery;
use extension_management_contracts::responses::mcp::McpDisconnectResponse200V2;

pub const MCP_DISCONNECT: SdkContract = SdkContract::v2("mcp.disconnect")
    .post("/mcp/{name}/disconnect")
    .public()
    .auth(Auth::scope("mcp:write"))
    .path_params::<McpDisconnectPath>()
    .query::<McpDisconnectQuery>()
    .tags(&["mcp"])
    .summary("断开 MCP 服务器（v2：完整状态）")
    .description("断开指定的 MCP 服务器连接。v2 返回完整状态信息（不降级为 boolean）。")
    .returns(Response::json::<McpDisconnectResponse200V2>(
        200,
        "McpDisconnectResponse",
        "已断开的 MCP 服务器（v2：完整状态）",
    ));
