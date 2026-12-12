use crate::{Auth, Response, SdkContract};
use extension_management_contracts::requests::mcp::McpConnectPath;
use extension_management_contracts::requests::mcp::McpConnectQuery;
use extension_management_contracts::responses::mcp::McpConnectResponse200V2;

pub const MCP_CONNECT: SdkContract = SdkContract::v2("mcp.connect")
    .post("/mcp/{name}/connect")
    .public()
    .auth(Auth::scope("mcp:write"))
    .path_params::<McpConnectPath>()
    .query::<McpConnectQuery>()
    .tags(&["mcp"])
    .summary("连接 MCP 服务器（v2：完整状态）")
    .description("连接（或重连）指定的 MCP 服务器。v2 返回完整状态信息（不降级为 boolean）。")
    .returns(Response::json::<McpConnectResponse200V2>(
        200,
        "McpConnectResponse",
        "已连接的 MCP 服务器（v2：完整状态）",
    ));
