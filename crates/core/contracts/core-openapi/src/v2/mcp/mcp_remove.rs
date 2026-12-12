use crate::{Auth, Response, SdkContract};
use extension_management_contracts::requests::mcp::McpRemovePath;
use extension_management_contracts::requests::mcp::McpRemoveQuery;
use extension_management_contracts::responses::mcp::McpRemoveResponse200;

pub const MCP_REMOVE: SdkContract = SdkContract::v2("mcp.remove")
    .delete("/mcp/{name}")
    .public()
    .auth(Auth::scope("mcp:write"))
    .path_params::<McpRemovePath>()
    .query::<McpRemoveQuery>()
    .tags(&["mcp"])
    .summary("移除 MCP 服务器")
    .returns(Response::json::<McpRemoveResponse200>(
        200,
        "DeleteResponse",
        "已移除的 MCP 服务器",
    ));
