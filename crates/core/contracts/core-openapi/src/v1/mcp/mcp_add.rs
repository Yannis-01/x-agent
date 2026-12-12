use crate::{Auth, Body, Response, SdkContract};
use extension_management_contracts::requests::mcp::McpAddBody;
use extension_management_contracts::requests::mcp::McpAddQuery;
use extension_management_contracts::responses::mcp::McpAddResponse200;

pub const MCP_ADD: SdkContract = SdkContract::v1("mcp.add")
    .post("/mcp")
    .public()
    .auth(Auth::scope("mcp:write"))
    .query::<McpAddQuery>()
    .body(Body::required_json::<McpAddBody>("McpAddRequest"))
    .tags(&["mcp"])
    .summary("添加 MCP 服务器")
    .description("添加 MCP 服务器。使用 source=\"market\" 从 AI Market 添加（等效于 CLI `mcp add <mcp-id>`），或使用 source=\"config\" 传入完整配置对象添加（等效于 CLI `mcp add-json`）。")
    .returns(Response::json::<McpAddResponse200>(200, "McpAddResponse", "MCP 服务器已添加"));
