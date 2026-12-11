use crate::{Auth, Response, SdkContract};
use extension_management_contracts::responses::mcp::McpKillResponse200;

pub const MCP_KILL: SdkContract = SdkContract::v2("mcp.kill")
    .post("/mcp/kill")
    .public()
    .auth(Auth::root())
    .tags(&["mcp"])
    .summary("释放全部已连接 MCP 子进程资源")
    .description("遍历所有已连接 server 执行 clearServerCache，清理内存追踪，发布 mcp.session_update(removed) + mcp.status(disabled) 事件。不写 disabledMcpServers 配置（与 disconnect 的核心差异）。单个 server cleanup 失败不阻塞其余，killed 仅计成功数。")
    .returns(Response::json::<McpKillResponse200>(200, "McpKillResponse", "Killed MCP servers"));
