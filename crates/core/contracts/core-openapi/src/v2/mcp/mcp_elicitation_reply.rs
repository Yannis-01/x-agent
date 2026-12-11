use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::mcp::McpElicitationReplyBody;
use core_wire::requests::mcp::McpElicitationReplyPath;
use core_wire::responses::mcp::McpElicitationReplyResponse200;

/// `POST /mcp/{name}/elicitation/reply` — 回复 MCP elicitation 请求。
pub const MCP_ELICITATION_REPLY: SdkContract = SdkContract::v2("mcp.elicitation.reply")
    .post("/mcp/{name}/elicitation/reply")
    .internal()
    .auth(Auth::scope("mcp:write"))
    .path_params::<McpElicitationReplyPath>()
    .body(Body::required_json::<McpElicitationReplyBody>("McpElicitationReplyRequest"))
    .tags(&["mcp"])
    .capability("mcp", "elicitation_reply")
    .summary("回复 MCP elicitation 请求")
    .description("MCP 服务器在执行工具时主动向用户请求额外信息（elicitation）。HTTP 客户端通过此接口提交用户的回复（accept/decline/cancel + 可选表单内容），服务器查找匹配的 pending elicitation 并解析。")
    .returns(Response::json::<McpElicitationReplyResponse200>(200, "McpElicitationReplyResponse", "回复结果"));
