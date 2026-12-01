use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::app::AppAgentsQuery;
use core_wire::responses::app::AppAgentsResponse200;

pub const APP_AGENTS: Contract = Contract {
    id: "app.agents",
    visibility: "public",
    clientMethod: Some("agents"),
    requestType: RequestType::Void,
    responseType: "AgentInfoArray",
    method: "GET",
    path: "/agent",
    tags: &["app"],
    summary: "List agents",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<AppAgentsQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Agents",
        schema: Some(Schema::for_alias::<AppAgentsResponse200, _>(
            core_wire::responses::app::AgentInfoArraySchema,
        )),
    },
    capability: Capability {
        resource: "app",
        action: "agents",
    },
};
