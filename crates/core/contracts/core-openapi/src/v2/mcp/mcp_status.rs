use crate::{Auth, Response, Schema, SdkContract};
use extension_management_contracts::requests::mcp::McpStatusQuery;
use extension_management_contracts::responses::mcp::McpStatusResponse200;

pub const MCP_STATUS: SdkContract = SdkContract::v2("mcp.status")
    .get("/mcp")
    .public()
    .auth(Auth::scope("mcp:read"))
    .query::<McpStatusQuery>()
    .tags(&["mcp"])
    .summary("获取 MCP 状态")
    .returns(Response::json_schema(
        200,
        "McpStatusDetailMap",
        "MCP 服务器状态",
        Schema::for_alias::<McpStatusResponse200, _>(
            extension_management_contracts::responses::mcp::McpStatusDetailMapSchema,
        ),
    ));
