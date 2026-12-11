use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::agent::AgentCreateBody;
use core_wire::responses::agent::AgentCreateResponse200;

/// `POST /agent/create` — Create custom agent.
pub const AGENT_CREATE: SdkContract = SdkContract::v2("agent.create")
    .post("/agent/create")
    .internal()
    .auth(Auth::scope("agent:write"))
    .body(Body::required_json::<AgentCreateBody>("AgentCreateRequest"))
    .tags(&["agent"])
    .client_method("createAgent")
    .summary("Create custom agent")
    .returns(Response::json::<AgentCreateResponse200>(
        200,
        "AgentCreateResponse",
        "Agent creation result with filePath",
    ));
