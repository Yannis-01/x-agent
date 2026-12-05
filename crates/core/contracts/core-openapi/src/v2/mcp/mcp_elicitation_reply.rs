use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::mcp::McpElicitationReplyBody;
use core_wire::requests::mcp::McpElicitationReplyPath;
use core_wire::responses::mcp::McpElicitationReplyResponse200;

/// `POST /mcp/{name}/elicitation/reply` — 回复 MCP elicitation 请求。
pub const MCP_ELICITATION_REPLY: Contract = Contract {
    id: "mcp.elicitation.reply",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<McpElicitationReplyBody>("McpElicitationReplyRequest", true),
    responseType: "McpElicitationReplyResponse",
    method: "POST",
    path: "/mcp/{name}/elicitation/reply",
    tags: &["mcp"],
    summary: "回复 MCP elicitation 请求",
    description: Some(
        "MCP 服务器在执行工具时主动向用户请求额外信息（elicitation）。HTTP 客户端通过此接口提交用户的回复（accept/decline/cancel + 可选表单内容），服务器查找匹配的 pending elicitation 并解析。",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("mcp:write"),
    },
    paramsSchema: Some(Schema::derived::<McpElicitationReplyPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "回复结果",
        schema: Some(Schema::derived::<McpElicitationReplyResponse200>()),
    },
    capability: Capability {
        resource: "mcp",
        action: "elicitation_reply",
    },
};
