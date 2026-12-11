use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::agent::AgentDeleteBody;
use core_wire::requests::agent::AgentDeleteQuery;
use core_wire::responses::agent::AgentDeleteResponse200;

/// `POST /agent/delete` — Delete custom agent.
pub const AGENT_DELETE: SdkContract = SdkContract::v2("agent.delete")
    .post("/agent/delete")
    .internal()
    .auth(Auth::scope("agent:write"))
    .query::<AgentDeleteQuery>()
    .body(Body::required_json::<AgentDeleteBody>("AgentDeleteRequest"))
    .tags(&["agent"])
    .client_method("deleteAgent")
    .summary("Delete custom agent")
    .returns(Response::json::<AgentDeleteResponse200>(
        200,
        "AgentDeleteResponse",
        "Agent deletion result with fileDeleted and disabledWritten status",
    ));
