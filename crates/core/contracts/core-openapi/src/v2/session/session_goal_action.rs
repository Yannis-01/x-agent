use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionGoalActionBody;
use core_wire::requests::session::SessionGoalActionPath;
use core_wire::requests::session::SessionGoalActionQuery;
use core_wire::responses::session::SessionGoalActionResponse200;

/// `POST /session/{sessionID}/goal` — Execute goal action (show/set/budget/pause/resume/clear).
pub const SESSION_GOAL_ACTION: Contract = Contract {
    id: "session.goal.action",
    visibility: "internal",
    clientMethod: Some("goalAction"),
    requestType: RequestType::json::<SessionGoalActionBody>("GoalActionRequest", true),
    responseType: "ThreadGoal",
    method: "POST",
    path: "/session/{sessionID}/goal",
    tags: &["session"],
    summary: "Execute goal action (show/set/budget/pause/resume/clear)",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::derived::<SessionGoalActionPath>()),
    querySchema: Some(Schema::derived::<SessionGoalActionQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "ThreadGoal result (null for show/clear with no goal)",
        schema: Some(Schema::for_alias::<SessionGoalActionResponse200, _>(
            core_wire::responses::session::ThreadGoalSchema,
        )),
    },
    capability: Capability {
        resource: "session",
        action: "goal",
    },
};
