use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use extension_management_contracts::responses::mcp::McpKillResponse200;

pub const MCP_KILL: Contract = Contract {
    id: "mcp.kill",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "McpKillResponse",
    method: "POST",
    path: "/mcp/kill",
    tags: &["mcp"],
    summary: "释放全部已连接 MCP 子进程资源",
    description: Some(
        "遍历所有已连接 server 执行 clearServerCache，清理内存追踪，发布 mcp.session_update(removed) + mcp.status(disabled) 事件。不写 disabledMcpServers 配置（与 disconnect 的核心差异）。单个 server cleanup 失败不阻塞其余，killed 仅计成功数。",
    ),
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Killed MCP servers",
        schema: Some(Schema::of::<McpKillResponse200>()),
    },
    capability: Capability {
        resource: "mcp",
        action: "kill",
    },
};
