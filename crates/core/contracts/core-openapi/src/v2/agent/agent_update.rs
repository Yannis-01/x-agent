use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::agent::AgentUpdateBody;
use core_wire::responses::agent::AgentUpdateResponse200;

/// `POST /agent/update` — Update custom agent configuration.
pub const AGENT_UPDATE: SdkContract = SdkContract::v2("agent.update")
    .post("/agent/update")
    .internal()
    .auth(Auth::scope("agent:write"))
    .body(Body::required_json::<AgentUpdateBody>("AgentUpdateRequest"))
    .tags(&["agent"])
    .client_method("updateAgent")
    .summary("Update custom agent configuration")
    .returns(Response::json::<AgentUpdateResponse200>(
        200,
        "AgentUpdateResponse",
        "Agent update result with filePath",
    ));
