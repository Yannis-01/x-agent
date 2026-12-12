use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::app::AppAgentsQuery;
use core_wire::responses::app::AppAgentsResponse200;

pub const APP_AGENTS: SdkContract = SdkContract::v1("app.agents")
    .get("/agent")
    .public()
    .auth(Auth::scope("discovery:read"))
    .query::<AppAgentsQuery>()
    .tags(&["app"])
    .client_method("agents")
    .summary("List agents")
    .returns(Response::json_schema(
        200,
        "AgentInfoArray",
        "Agents",
        Schema::for_alias::<AppAgentsResponse200, _>(
            core_wire::responses::app::AgentInfoArraySchema,
        ),
    ));
