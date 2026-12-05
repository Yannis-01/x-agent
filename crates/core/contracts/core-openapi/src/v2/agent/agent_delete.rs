use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::agent::AgentDeleteBody;
use core_wire::requests::agent::AgentDeleteQuery;
use core_wire::responses::agent::AgentDeleteResponse200;

/// `POST /agent/delete` — Delete custom agent.
pub const AGENT_DELETE: Contract = Contract {
    id: "agent.delete",
    visibility: "internal",
    clientMethod: Some("deleteAgent"),
    requestType: RequestType::json::<AgentDeleteBody>("AgentDeleteRequest", true),
    responseType: "AgentDeleteResponse",
    method: "POST",
    path: "/agent/delete",
    tags: &["agent"],
    summary: "Delete custom agent",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("agent:write"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<AgentDeleteQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Agent deletion result with fileDeleted and disabledWritten status",
        schema: Some(Schema::derived::<AgentDeleteResponse200>()),
    },
    capability: Capability {
        resource: "agent",
        action: "delete",
    },
};
