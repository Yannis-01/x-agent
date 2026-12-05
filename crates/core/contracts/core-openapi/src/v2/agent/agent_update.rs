use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::agent::AgentUpdateBody;
use core_wire::responses::agent::AgentUpdateResponse200;

/// `POST /agent/update` — Update custom agent configuration.
pub const AGENT_UPDATE: Contract = Contract {
    id: "agent.update",
    visibility: "internal",
    clientMethod: Some("updateAgent"),
    requestType: RequestType::json::<AgentUpdateBody>("AgentUpdateRequest", true),
    responseType: "AgentUpdateResponse",
    method: "POST",
    path: "/agent/update",
    tags: &["agent"],
    summary: "Update custom agent configuration",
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
        description: "Agent update result with filePath",
        schema: Some(Schema::derived::<AgentUpdateResponse200>()),
    },
    capability: Capability {
        resource: "agent",
        action: "update",
    },
};
