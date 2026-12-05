use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::agent::AgentAddBody;
use core_wire::responses::agent::AgentAddResponse200;

/// `POST /agent/add` — 从 AI 应用市场安装 Agent。
pub const AGENT_ADD: Contract = Contract {
    id: "agent.add",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<AgentAddBody>("AgentAddRequest", true),
    responseType: "AgentAddResponse",
    method: "POST",
    path: "/agent/add",
    tags: &["agent"],
    summary: "从 AI 应用市场安装 Agent",
    description: None,
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "安装结果（成功或失败均返回 200）",
        schema: Some(Schema::derived::<AgentAddResponse200>()),
    },
    capability: Capability {
        resource: "agent",
        action: "add",
    },
};
