use crate::{Auth, Body, Response, Schema, SdkContract};
use core_wire::requests::session::SessionGoalActionBody;
use core_wire::requests::session::SessionGoalActionPath;
use core_wire::requests::session::SessionGoalActionQuery;
use core_wire::responses::session::SessionGoalActionResponse200;

/// `POST /session/{sessionID}/goal` — Execute goal action (show/set/budget/pause/resume/clear).
pub const SESSION_GOAL_ACTION: SdkContract = SdkContract::v2("session.goal.action")
    .post("/session/{sessionID}/goal")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionGoalActionPath>()
    .query::<SessionGoalActionQuery>()
    .body(Body::required_json::<SessionGoalActionBody>(
        "GoalActionRequest",
    ))
    .tags(&["session"])
    .capability("session", "goal")
    .client_method("goalAction")
    .summary("Execute goal action (show/set/budget/pause/resume/clear)")
    .returns(Response::json_schema(
        200,
        "ThreadGoal",
        "ThreadGoal result (null for show/clear with no goal)",
        Schema::for_alias::<SessionGoalActionResponse200, _>(
            core_wire::responses::session::ThreadGoalSchema,
        ),
    ));
