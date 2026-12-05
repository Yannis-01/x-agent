use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::agent::AgentCreateBody;
use core_wire::responses::agent::AgentCreateResponse200;

/// `POST /agent/create` — Create custom agent.
pub const AGENT_CREATE: Contract = Contract {
    id: "agent.create",
    visibility: "internal",
    clientMethod: Some("createAgent"),
    requestType: RequestType::json::<AgentCreateBody>("AgentCreateRequest", true),
    responseType: "AgentCreateResponse",
    method: "POST",
    path: "/agent/create",
    tags: &["agent"],
    summary: "Create custom agent",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("agent:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Agent creation result with filePath",
        schema: Some(Schema::derived::<AgentCreateResponse200>()),
    },
    capability: Capability {
        resource: "agent",
        action: "create",
    },
};
